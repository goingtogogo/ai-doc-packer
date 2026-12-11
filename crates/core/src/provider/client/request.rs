//! Our request in rig's terms.

use rig_core::completion::{CompletionRequest, ToolDefinition};
use rig_core::message::{
    AssistantContent, AssistantMessage, CallId, ImageMediaType, Message as RigMessage, MimeType,
    ToolName, UserContent,
};
use serde_json::Value;

use crate::provider::{ChatRequest, ContentPart, Message, ProviderError, Role};

/// Our request in rig's terms.
pub(super) fn rig_request(request: &ChatRequest) -> Result<CompletionRequest, ProviderError> {
    let mut messages = Vec::new();
    for (position, message) in request.messages.iter().enumerate() {
        messages.push(rig_message(message, &request.messages[..position])?);
    }
    let Some(last) = messages.pop() else {
        return Err(bad_request("a request needs at least one message"));
    };
    let mut rig_request = CompletionRequest::new(last).messages(messages);
    if let Some(max_tokens) = request.max_tokens {
        rig_request = rig_request.max_tokens(u64::from(max_tokens));
    }
    let mut tools = Vec::new();
    for tool in &request.tools {
        tools.push(ToolDefinition::new(
            tool_name(&tool.name)?,
            tool.description.clone(),
            tool.parameters.clone(),
        ));
    }
    if !tools.is_empty() {
        rig_request = rig_request.tools(tools);
    }
    // The schema goes as a plain field: rig's `output_schema` adds a `title` and re-sorts
    // `required`, a body Nebius was never shown to accept (#113).
    let mut params = request.extra.clone();
    if let Some(json_schema) = &request.json_schema {
        params.insert(
            "response_format".to_string(),
            serde_json::json!({
                "type": "json_schema",
                "json_schema": {
                    "name": json_schema.name,
                    "strict": true,
                    "schema": json_schema.schema,
                },
            }),
        );
    }
    if !params.is_empty() {
        rig_request = rig_request.additional_params(Value::Object(params));
    }
    Ok(rig_request)
}

/// One message in rig's terms. `earlier` is the conversation before it: a tool answer
/// needs the name of the call it answers, which only the assistant turn holds.
pub(super) fn rig_message(
    message: &Message,
    earlier: &[Message],
) -> Result<RigMessage, ProviderError> {
    let text = || {
        let parts: Vec<&str> = message
            .content
            .iter()
            .filter_map(|part| match part {
                ContentPart::Text { text } => Some(text.as_str()),
                ContentPart::Image { .. } => None,
            })
            .collect();
        parts.concat()
    };
    Ok(match message.role {
        Role::System => RigMessage::System { content: text() },
        Role::User => {
            let mut content = Vec::new();
            for part in &message.content {
                content.push(match part {
                    ContentPart::Text { text } => UserContent::text(text.clone()),
                    ContentPart::Image {
                        mime_type,
                        data_base64,
                    } => UserContent::image_base64(
                        data_base64.clone(),
                        ImageMediaType::from_mime_type(mime_type),
                        None,
                    ),
                });
            }
            RigMessage::User { content }
        }
        Role::Assistant => {
            let mut content = Vec::new();
            let text = text();
            if !text.is_empty() {
                content.push(AssistantContent::text(text));
            }
            for call in &message.tool_calls {
                let arguments = serde_json::from_str(&call.arguments)
                    .unwrap_or_else(|_| Value::String(call.arguments.clone()));
                content.push(AssistantContent::tool_call(
                    call.id.clone(),
                    tool_name(&call.name)?,
                    arguments,
                ));
            }
            RigMessage::Assistant(AssistantMessage::new(content))
        }
        Role::Tool => {
            let id = message.tool_call_id.clone().unwrap_or_default();
            let name = earlier
                .iter()
                .flat_map(|message| &message.tool_calls)
                .find(|call| call.id == id)
                .map(|call| call.name.as_str())
                .unwrap_or_default();
            RigMessage::tool_result(CallId::from_wire(id), tool_name(name)?, text())
        }
    })
}

pub(super) fn tool_name(name: &str) -> Result<ToolName, ProviderError> {
    ToolName::new(name).map_err(|_| bad_request("a tool has no name"))
}

/// A request we refuse to send. 400 because, like the server's own 400, sending it again
/// cannot help.
pub(super) fn bad_request(message: &str) -> ProviderError {
    ProviderError::Http {
        status: 400,
        message: format!("{message} (not sent)"),
    }
}

/// The id of the first assistant tool call that no later `Tool` message answers, if any.
pub(super) fn unanswered_tool_call(messages: &[Message]) -> Option<&str> {
    for (position, message) in messages.iter().enumerate() {
        for call in &message.tool_calls {
            let answered = messages[position + 1..].iter().any(|later| {
                later.role == Role::Tool && later.tool_call_id.as_deref() == Some(&call.id)
            });
            if !answered {
                return Some(&call.id);
            }
        }
    }
    None
}
