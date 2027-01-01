//! A model on this Mac must be reached directly: through the Mac's proxy, the documents
//! would leave it. Own binary with one test, so setting env vars can't race.

use std::ops::ControlFlow;

use doc_packer_core::provider::{ApiKey, ChatRequest, Message, Provider};

#[test]
fn a_model_on_this_mac_is_never_reached_through_a_proxy() {
    let mut proxy = mockito::Server::new();
    let through_proxy = proxy
        .mock("POST", mockito::Matcher::Any)
        .with_status(502)
        .expect(0)
        .create();
    // SAFETY: the only test in this process, so no other thread reads the environment
    // while it changes.
    unsafe {
        std::env::set_var("HTTP_PROXY", proxy.url());
        std::env::set_var("http_proxy", proxy.url());
        std::env::remove_var("NO_PROXY");
        std::env::remove_var("no_proxy");
    }

    let mut model = mockito::Server::new();
    let answer = model
        .mock("POST", "/v1/chat/completions")
        .with_header("content-type", "text/event-stream")
        .with_body(concat!(
            r#"data: {"choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]}"#,
            "\n\ndata: [DONE]\n\n",
        ))
        .create();

    let key = ApiKey::new("test-key-not-real").unwrap();
    let provider = Provider::live(&format!("{}/v1", model.url()), &key);
    let request = ChatRequest::new("m", vec![Message::user("hi")]);
    let reply = provider.chat(&request, &mut |_| ControlFlow::Continue(()));

    through_proxy.assert();
    assert!(reply.is_ok(), "{reply:?}");
    answer.assert();
}
