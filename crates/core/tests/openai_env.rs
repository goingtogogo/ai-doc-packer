//! The OpenAI provider must never forward `OPENAI_ORG_ID` / `OPENAI_PROJECT_ID` as headers
//! (the crate reads them from the environment). A separate test binary, so setting the
//! variables can't race with other tests: Cargo runs each file in `tests/` as its own
//! process, and this file has one test.

use std::ops::ControlFlow;

use aidm_core::provider::{ApiKey, ChatRequest, LlmProvider, Message, OpenAiProvider};
use mockito::Matcher;

#[test]
fn openai_account_ids_in_the_environment_are_never_sent() {
    // SAFETY: the only test in this process, so no other thread reads the environment
    // while it changes.
    unsafe {
        std::env::set_var("OPENAI_ORG_ID", "org-from-env");
        std::env::set_var("OPENAI_PROJECT_ID", "proj-from-env");
    }

    let mut server = mockito::Server::new();
    // A request carrying either header doesn't match, so mockito answers 501 and the
    // call fails.
    let mock = server
        .mock("POST", "/v1/chat/completions")
        .match_header("openai-organization", Matcher::Missing)
        .match_header("openai-project", Matcher::Missing)
        .with_header("content-type", "text/event-stream")
        .with_body(concat!(
            r#"data: {"choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]}"#,
            "\n\ndata: [DONE]\n\n",
        ))
        .create();

    let key = ApiKey::new("test-key-not-real").unwrap();
    let provider = OpenAiProvider::new(&format!("{}/v1", server.url()), &key).unwrap();
    let request = ChatRequest::new("m", vec![Message::user("hi")]);
    let reply = provider.chat(&request, &mut |_| ControlFlow::Continue(()));

    assert!(reply.is_ok(), "{reply:?}");
    mock.assert();
}
