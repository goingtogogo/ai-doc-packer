//! The JSON body the async-openai client sent before #113, copied from `openai.rs` on
//! main. Nebius accepted this shape live, so tests pin rig's body against it.

use serde_json::{Map, Value, json};

use super::{ChatRequest, ContentPart, Message};

pub(crate) fn old_body(request: &ChatRequest) -> Value {
    // Extra fields go in first, so the fields set below always win: an `extra` entry can
    // add `chat_template_kwargs` or `temperature`, but can't replace the model or messages.
    let mut body: Map<String, Value> = request.extra.clone();
    body.insert("model".into(), json!(request.model));
    let messages: Vec<Value> = request.messages.iter().map(message_json).collect();
    body.insert("messages".into(), Value::Array(messages));
    body.insert("stream".into(), json!(true));
    // Without this a stream carries no token counts at all.
    body.insert("stream_options".into(), json!({"include_usage": true}));
    if let Some(max_tokens) = request.max_tokens {
        body.insert("max_tokens".into(), json!(max_tokens));
    }
    if let Some(schema) = &request.json_schema {
        body.insert(
            "response_format".into(),
            json!({
                "type": "json_schema",
                "json_schema": {"name": schema.name, "strict": true, "schema": schema.schema},
            }),
        );
    }
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.parameters,
                    },
                })
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
    }
    Value::Object(body)
}

/// One message as the API expects it.
fn message_json(message: &Message) -> Value {
    let mut out = Map::new();
    out.insert("role".into(), json!(message.role));
    out.insert("content".into(), content_json(message));
    if !message.tool_calls.is_empty() {
        let calls: Vec<Value> = message
            .tool_calls
            .iter()
            .map(|call| {
                json!({
                    "id": call.id,
                    "type": "function",
                    "function": {"name": call.name, "arguments": call.arguments},
                })
            })
            .collect();
        out.insert("tool_calls".into(), Value::Array(calls));
    }
    if let Some(id) = &message.tool_call_id {
        out.insert("tool_call_id".into(), json!(id));
    }
    Value::Object(out)
}

/// A message's content: a plain string when it is only text (the shape every server
/// takes), a list of parts when it has an image.
fn content_json(message: &Message) -> Value {
    let has_image = message
        .content
        .iter()
        .any(|part| matches!(part, ContentPart::Image { .. }));
    if has_image {
        let parts: Vec<Value> = message
            .content
            .iter()
            .map(|part| match part {
                ContentPart::Text { text } => json!({"type": "text", "text": text}),
                ContentPart::Image {
                    mime_type,
                    data_base64,
                } => json!({
                    "type": "image_url",
                    "image_url": {"url": format!("data:{mime_type};base64,{data_base64}")},
                }),
            })
            .collect();
        return Value::Array(parts);
    }
    if message.content.is_empty() && !message.tool_calls.is_empty() {
        // A turn that is only tool calls: `null`, as OpenAI itself sends it. Some servers
        // reject an empty string here.
        return Value::Null;
    }
    let texts: Vec<&str> = message
        .content
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } => Some(text.as_str()),
            ContentPart::Image { .. } => None,
        })
        .collect();
    json!(texts.join("\n"))
}

/// Fails unless every body rig sent through `mock` is the one the old client built for
/// the same request. Writes both to `AIDM_WIRE_DUMP/<name>-<n>-{rig,old}.json` if set.
pub(crate) fn assert_same_wire(name: &str, mock: &super::MockProvider) {
    let requests = mock.requests();
    let bodies = mock.bodies();
    assert_eq!(requests.len(), bodies.len());
    assert!(!bodies.is_empty(), "{name}: nothing was sent");
    for (n, (request, rig)) in requests.iter().zip(&bodies).enumerate() {
        let old = old_body(request);
        if let Ok(dir) = std::env::var("AIDM_WIRE_DUMP") {
            let pretty = |v: &Value| serde_json::to_string_pretty(v).unwrap();
            std::fs::write(format!("{dir}/{name}-{n}-rig.json"), pretty(rig)).unwrap();
            std::fs::write(format!("{dir}/{name}-{n}-old.json"), pretty(&old)).unwrap();
        }
        assert_eq!(rig, &old, "{name} request {n}");
    }
}
