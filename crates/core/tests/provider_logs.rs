//! No request or reply body may reach the logs (spec §11). Own binary with one test, so a
//! global subscriber sees every line.

use std::io::Write;
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};

use doc_packer_core::provider::{ApiKey, ChatRequest, Message, Provider};
use doc_packer_core::telemetry::log_filter;
use tracing_subscriber::layer::{Layer as _, SubscriberExt as _};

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
    let subscriber = tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer()
            .with_writer(move || writer.clone())
            .with_filter(log_filter()),
    );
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
        // An error reported inside a 200 stream: rig logs its message at WARN.
        (
            200,
            sse,
            "data: {\"error\": {\"message\": \"SECRET in-band\"}}\n\n",
        ),
    ] {
        let mut server = mockito::Server::new();
        server
            .mock("POST", "/v1/chat/completions")
            .with_status(status)
            .with_header("content-type", content_type)
            .with_body(body)
            .create();
        let provider = Provider::live(&format!("{}/v1", server.url()), &key);
        let outcome = provider.chat(&request, &mut |_| ControlFlow::Continue(()));
        let error = outcome.expect_err("every body here is an error");
        assert!(
            !format!("{error:?}").contains("SECRET in-band"),
            "{error:?}"
        );
    }

    let written = String::from_utf8_lossy(&logs.0.lock().unwrap()).to_string();
    // Proves the capture works, so a pass below means something.
    assert!(written.contains("hyper"), "nothing was captured");
    assert!(!written.contains("SECRET"), "{written}");
}
