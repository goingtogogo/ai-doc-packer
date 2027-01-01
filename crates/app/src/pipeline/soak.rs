//! A long mock chat session on the v1 corpus, run as the panel runs it, to check memory (#142).
//! Slow, so ignored: `cargo test --release -p doc-packer soak -- --ignored --nocapture`

use super::*;
use crate::chat::{Transcript, history_turn};
use crate::meter::SessionMeter;
use doc_packer_core::provider::{
    ChatResponse, FinishReason, MockProvider, MockStep, ProviderConfig, ToolCall, Usage,
};
use std::fs;
use std::path::Path;
use std::sync::mpsc;
use tempfile::TempDir;

const MESSAGES: usize = 1000;
const SAMPLE_EVERY: usize = 250;

fn reply(content: &str, tool_calls: Vec<ToolCall>) -> MockStep {
    let finish_reason = if tool_calls.is_empty() {
        FinishReason::Stop
    } else {
        FinishReason::ToolCalls
    };
    MockStep::Reply(ChatResponse {
        content: content.to_string(),
        tool_calls,
        usage: Usage::default(),
        finish_reason,
        latency_ms: 1,
        ttft_ms: None,
    })
}

/// One reply per v1 file and more; the unused ones are never read.
fn classify_steps() -> Vec<MockStep> {
    let json = serde_json::json!({
        "doc_type": "passport", "confidence": 0.9, "person_name": "Jordan Fixture",
        "issue_date": "2020-01-01", "expiry_date": "2030-01-01", "period_start": null,
        "period_end": null, "issuer": null, "evidence": "synthetic"
    });
    (0..100)
        .map(|_| reply(&json.to_string(), Vec::new()))
        .collect()
}

/// Every 5th message is a pack button whose agent fails, so the rules build the card; the
/// rest are questions that search and answer.
fn agent_steps(n: usize) -> Vec<MockStep> {
    if n % 5 == 4 {
        return vec![MockStep::Http {
            status: 500,
            message: "synthetic".into(),
        }];
    }
    let search = ToolCall {
        id: "call-1".into(),
        name: "search_documents".into(),
        arguments: "{}".into(),
    };
    vec![
        reply("", vec![search]),
        reply("Your passport [d1] expires on 2030-01-01.", Vec::new()),
    ]
}

/// Bytes allocated and not yet freed, from macOS `heap`. Exact, unlike RSS, which drops
/// when macOS compresses pages.
fn live_heap_bytes() -> u64 {
    let pid = std::process::id().to_string();
    let out = std::process::Command::new("heap")
        .arg(&pid)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    // The summary line reads "All zones: 2947 nodes (572800 bytes)".
    let line = text.lines().find(|line| line.contains(" nodes (")).unwrap();
    let bytes = line.split('(').nth(1).unwrap().split(' ').next().unwrap();
    bytes.parse().unwrap()
}

#[test]
#[ignore = "slow soak run; see the module comment"]
fn soak_a_long_session() {
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/corpus/v1/jordan");
    let data = TempDir::new().unwrap();
    let packs_dir = crate::backend::packs_dir(None);
    let pack = Packs::open(&packs_dir).unwrap().named("uk-visa").unwrap();
    let mut transcript = Transcript::default();
    let mut history = Vec::new();

    // As in the app's mock mode (`Backend::Mock`): one mock for the whole session.
    let agent = (0..MESSAGES).flat_map(agent_steps).collect();
    let mock = MockProvider::by_role(classify_steps(), agent).without_log();
    for n in 0..MESSAGES {
        let request = if n % 5 == 4 {
            Request::Pack(pack.clone())
        } else {
            Request::Question("When does my passport expire?".into())
        };
        let input = RunInput {
            db_path: data.path().join("index.sqlite"),
            folders: vec![fs::canonicalize(&corpus).unwrap()],
            request,
            history: history.clone(),
            plan: None,
            packs_dir: packs_dir.clone(),
            owner: OwnerProfile {
                name: "Jordan Fixture".into(),
                aliases: Vec::new(),
            },
            as_of: "2026-12-10".parse().unwrap(),
            classify: ClassifySetup {
                cache_dir: data.path().join("cache"),
                config: ProviderConfig::default(),
                local_model: None,
                meter: Arc::new(SessionMeter::default()),
            },
            files: crate::follow::Follower::default().within_limit(),
        };
        transcript.user("When does my passport expire?");
        let (tx, rx) = mpsc::channel();
        let result = run_message(
            &input,
            &Provider::mock(&mock),
            &Arc::new(Consent::allowed()),
            &Arc::new(AtomicBool::new(false)),
            &tx,
        );
        drop(tx);
        for event in rx {
            transcript.apply(&event);
        }
        match result {
            Ok(RunEnd::Replied(reply)) => {
                transcript.end_reply(&reply.text);
                history.push(history_turn("question", &reply));
            }
            other => panic!("message {n} did not reply: {other:?}"),
        }
        if n % SAMPLE_EVERY == 0 || n == MESSAGES - 1 {
            println!(
                "  message {n:>4}: live heap {:>6} KiB, transcript {:>6} bytes",
                live_heap_bytes() / 1024,
                transcript.text().len()
            );
        }
    }
}
