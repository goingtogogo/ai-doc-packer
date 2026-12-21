//! Each agent turn logs inside a `model_call` span in its `agent` step span, with no text
//! or owner name (spec §9). Own binary: tracing caches interest per process.

use std::io::Write;
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};

use chrono::NaiveDate;
use doc_packer_core::agent::{Agent, Context};
use doc_packer_core::db::IndexDb;
use doc_packer_core::packs::parse_pack;
use doc_packer_core::planner::PlanDoc;
use doc_packer_core::pricing::Pricing;
use doc_packer_core::provider::{
    ChatResponse, FinishReason, MockProvider, MockStep, ModelRole, Provider, RoleConfig, ToolCall,
    Usage,
};
use doc_packer_core::rules::OwnerProfile;
use doc_packer_core::telemetry::{Step, TraceContext};
use doc_packer_core::types::{DocType, DocumentFields};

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

fn turn(id: &str, name: &str, arguments: &str) -> MockStep {
    MockStep::Reply(ChatResponse {
        content: String::new(),
        tool_calls: vec![ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
        }],
        usage: Usage {
            input_tokens: 10,
            output_tokens: 5,
            estimated: false,
        },
        finish_reason: FinishReason::ToolCalls,
        latency_ms: 5,
        ttft_ms: Some(1),
    })
}

#[test]
fn every_agent_turn_logs_inside_the_agent_step_with_no_content() {
    let logs = CapturedLogs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();

    let pack = parse_pack(
        "id: test\nname: Test\nrequirements:\n  - id: passport\n    label: Passport\n    \
         doc_types: [passport]\n    count: 1\n    rules: [not_expired]\n",
    )
    .unwrap();
    let documents = vec![PlanDoc {
        id: "d1".into(),
        hash: "hash-1".into(),
        fields: DocumentFields {
            doc_type: DocType::Passport,
            confidence: 0.9,
            person_name: Some("Robin Sample".into()),
            issue_date: None,
            expiry_date: NaiveDate::from_ymd_opt(2030, 1, 1),
            period_start: None,
            period_end: None,
            issuer: None,
            evidence: None,
        },
        text: "DOCUMENT-BODY-TEXT".into(),
        transcribed: false,
    }];
    let owner = OwnerProfile {
        name: "Robin Sample".into(),
        aliases: Vec::new(),
    };
    let provider = MockProvider::new(vec![
        turn("call_1", "read_document", r#"{"id": "d1"}"#),
        turn(
            "call_2",
            "propose_pack",
            r#"{"pack_id": "test", "items": [{"requirement_id": "passport", "doc_ids": ["d1"], "rationale": "ok"}]}"#,
        ),
        MockStep::Reply(ChatResponse {
            content: "Your pack is ready.".into(),
            tool_calls: Vec::new(),
            usage: Usage {
                input_tokens: 10,
                output_tokens: 5,
                estimated: false,
            },
            finish_reason: FinishReason::Stop,
            latency_ms: 5,
            ttft_ms: Some(1),
        }),
    ]);
    let role = RoleConfig::default_for(ModelRole::Plan);
    let pricing = Pricing::bundled().unwrap();
    let db = IndexDb::open_in_memory().unwrap();
    let agent = Agent {
        provider: &Provider::mock(&provider),
        role: &role,
        classify: &role,
        secondary: &role,
        pricing: &pricing,
    };
    let context = Context {
        packs: None,
        as_of: NaiveDate::from_ymd_opt(2026, 4, 10).unwrap(),
        owner: &owner,
    };
    let trace = TraceContext::new_run(Step::Plan);

    // Scoped, not global, so nothing outlives the test; safe here as no other test runs.
    let plan = tracing::subscriber::with_default(subscriber, || {
        agent.build_pack_from(
            &db,
            &context,
            &pack,
            documents,
            &trace.next_step(Step::Agent),
            &mut |_| ControlFlow::Continue(()),
        )
    })
    .unwrap()
    .plan;
    assert_eq!(plan.turns, 3);

    let written = String::from_utf8_lossy(&logs.0.lock().unwrap()).to_string();
    let calls: Vec<&str> = written
        .lines()
        .filter(|line| line.contains("model call finished"))
        .collect();
    assert_eq!(calls.len(), 3, "{written}");
    for line in calls {
        let step_at = line.find("step{").expect(line);
        let call_at = line.find("}:model_call{").expect(line);
        assert!(step_at < call_at, "{line}");
        assert!(line.contains("step=\"agent\""), "{line}");
        assert!(line.contains(trace.request_id()), "{line}");
    }
    assert!(!written.contains("DOCUMENT-BODY-TEXT"), "{written}");
    assert!(!written.contains("Robin Sample"), "{written}");
}
