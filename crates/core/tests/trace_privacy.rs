//! No document text, name, path or filename may reach a trace row or a trace log line
//! (spec §9, §11). The request, the reply and every error message below carry them; the
//! stored rows and the captured logs must not.
//!
//! A separate test binary with one test, so a global subscriber sees every log line.

use std::io::Write;
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};

use aidm_core::db::IndexDb;
use aidm_core::pricing::Pricing;
use aidm_core::provider::{
    ChatRequest, ChatResponse, FinishReason, Message, MockProvider, MockStep, ToolCall, Usage,
};
use aidm_core::telemetry::{Step, TraceContext, step_span, traced_chat};
use rusqlite::Connection;
use rusqlite::types::ValueRef;

const NAME: &str = "Alex Example";
const PATH: &str = "/Users/alex/Documents/visa/passport-scan.pdf";
const FILENAME: &str = "passport-scan.pdf";
const TEXT: &str = "P60 End of Year Certificate tax year 2024 to 2025";
const SENTINELS: [&str; 4] = [NAME, PATH, FILENAME, TEXT];

/// Everything sensitive at once, as a server or model might echo it back.
fn leak() -> String {
    format!("{NAME} {PATH} {FILENAME} {TEXT}")
}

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
fn no_document_text_names_paths_or_filenames_reach_traces() {
    let logs = CapturedLogs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();

    let dir = tempfile::TempDir::new().unwrap();
    let db_path = dir.path().join("index.sqlite");
    let db = IndexDb::open(&db_path).unwrap();
    let pricing = Pricing::bundled().unwrap();

    let mut request = ChatRequest::new(
        "MiniMaxAI/MiniMax-M3.1-Flash",
        vec![
            Message::system("Classify the document."),
            Message::user(leak()),
            Message::user_with_image(leak(), "image/jpeg", "AAAA"),
        ],
    );
    request.prompt_version = Some("classify-v1".into());

    let reply = ChatResponse {
        content: leak(),
        tool_calls: vec![ToolCall {
            id: "call_1".into(),
            name: "get_document".into(),
            arguments: format!("{{\"path\": \"{PATH}\"}}"),
        }],
        usage: Usage {
            input_tokens: 10,
            output_tokens: 5,
            estimated: false,
        },
        finish_reason: FinishReason::Stop,
        latency_ms: 12,
        ttft_ms: Some(3),
    };
    let steps = vec![
        MockStep::Reply(reply.clone()),
        MockStep::Http {
            status: 400,
            message: format!("invalid request: {}", leak()),
        },
        MockStep::Http {
            status: 500,
            message: leak(),
        },
        MockStep::Network { message: leak() },
        MockStep::Timeout,
        // Stopped by the user below.
        MockStep::Reply(reply),
    ];
    let calls = steps.len();
    let provider = MockProvider::new(steps);
    let context = TraceContext::new_run(Step::Classify);
    let step = step_span(&context).entered();
    for call in 0..calls {
        let stop = call == calls - 1;
        let (_, record) = traced_chat(
            &provider,
            &request,
            &mut |_| {
                if stop {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            },
            &context,
            &pricing,
        );
        db.insert_trace(&record).unwrap();
    }
    drop(step);
    drop(db);

    // Every column of every row, read raw, as text.
    let conn = Connection::open(&db_path).unwrap();
    let mut stmt = conn.prepare("SELECT * FROM traces").unwrap();
    let columns = stmt.column_count();
    let mut rows = stmt.query([]).unwrap();
    let mut stored = String::new();
    let mut row_count = 0;
    while let Some(row) = rows.next().unwrap() {
        row_count += 1;
        for index in 0..columns {
            let cell = match row.get_ref(index).unwrap() {
                ValueRef::Null => String::new(),
                ValueRef::Integer(value) => value.to_string(),
                ValueRef::Real(value) => value.to_string(),
                ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
                    String::from_utf8_lossy(bytes).to_string()
                }
            };
            stored.push_str(&cell);
            stored.push('\n');
        }
    }
    assert_eq!(row_count, calls);
    // Proves the rows were read, so a pass below means something.
    assert!(stored.contains("http_4xx") && stored.contains("cancelled"));

    let written = String::from_utf8_lossy(&logs.0.lock().unwrap()).to_string();
    assert!(
        written.contains("model call finished"),
        "nothing was logged"
    );
    assert!(written.contains("step=\"classify\"") || written.contains("step=classify"));

    for sentinel in SENTINELS {
        // Check a distinctive piece too, so a trimmed or re-cased copy is still caught.
        for needle in [sentinel, &sentinel[..sentinel.len().min(12)]] {
            assert!(
                !stored.contains(needle),
                "{needle:?} in a trace row:\n{stored}"
            );
            assert!(
                !written.contains(needle),
                "{needle:?} in the logs:\n{written}"
            );
        }
    }
}
