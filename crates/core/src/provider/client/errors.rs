//! Provider errors: rig's errors as ours, with short messages that are safe to keep.

use serde_json::Value;

use crate::provider::ProviderError;
use crate::provider::transport::{MockTimeout, ReplayMissed};

/// Server error text longer than this is cut, so an HTML error page doesn't fill a trace.
pub(super) const MAX_ERROR_MESSAGE_CHARS: usize = 300;

/// Enough of a server's error body to see which field it rejected.
pub(super) const MAX_PROBE_CHARS: usize = 4000;

/// rig's error as ours, so `error_kind()` can label it (spec §9). Error texts that may
/// quote the request or reply are never kept.
pub(crate) fn map_error(error: rig_core::ProviderError) -> ProviderError {
    use rig_core::ProviderError as Rig;
    // A transport's own error sits inside `Http`, which rig does not expose as a source.
    let transport_error: &(dyn std::error::Error + 'static) = match &error {
        Rig::Http(http) => http.as_ref(),
        other => other,
    };
    if let Some(missed) = find_source::<ReplayMissed>(transport_error) {
        return ProviderError::ReplayMiss {
            cassette: missed.cassette.clone(),
            reason: missed.reason.clone(),
        };
    }
    if find_source::<MockTimeout>(transport_error).is_some() {
        return ProviderError::Timeout;
    }
    match &error {
        Rig::ProviderResponse(response)
        | Rig::InvalidAuthentication(response)
        | Rig::CacheExpired { response, .. } => match response.status {
            Some(status) => ProviderError::Http {
                status: status.into(),
                message: error_message(&response.body),
            },
            // No status: an error event inside a 200 stream. Its text is the server's own
            // and may quote the request, so it is never passed on (spec §11).
            None => ProviderError::Network("the server reported an error mid-stream".to_string()),
        },
        Rig::Http(http) => match (http.non_success_status(), http.non_success_body()) {
            (Some(status), body) => ProviderError::Http {
                status: status.as_u16(),
                message: error_message(body.unwrap_or_default()),
            },
            (None, _)
                if find_source::<rig_reqwest::reqwest::Error>(&error)
                    .is_some_and(rig_reqwest::reqwest::Error::is_timeout) =>
            {
                ProviderError::Timeout
            }
            _ => ProviderError::Network("the connection failed or broke off".to_string()),
        },
        Rig::Stalled(_) => ProviderError::Timeout,
        Rig::Truncated => {
            ProviderError::Network("the stream ended before the reply finished".to_string())
        }
        _ => ProviderError::Network("the server's answer could not be read".to_string()),
    }
}

/// The first error of type `T` in `error`'s source chain, `error` itself included.
pub(super) fn find_source<'e, T: std::error::Error + 'static>(
    error: &'e (dyn std::error::Error + 'static),
) -> Option<&'e T> {
    let mut current = Some(error);
    while let Some(error) = current {
        if let Some(found) = error.downcast_ref::<T>() {
            return Some(found);
        }
        current = error.source();
    }
    None
}

/// The failure as the server put it, for `ErrorProbe` only: status and raw body, with the
/// API key hidden in case the server quotes it.
pub(super) fn error_detail(error: &rig_core::ProviderError, key: &str) -> String {
    use rig_core::ProviderError as Rig;
    let detail = match error {
        Rig::ProviderResponse(response)
        | Rig::InvalidAuthentication(response)
        | Rig::CacheExpired { response, .. } => match response.status {
            Some(status) => format!("HTTP {status}: {}", response.body),
            None => format!("error inside the stream: {}", response.body),
        },
        Rig::Http(http) => match (http.non_success_status(), http.non_success_body()) {
            (Some(status), body) => format!("HTTP {}: {}", status.as_u16(), body.unwrap_or("")),
            (None, _) => format!("{error}"),
        },
        other => format!("{other}"),
    };
    // Before the cut, which could leave half a key that no longer matches.
    let detail = if key.is_empty() {
        detail
    } else {
        detail.replace(key, "<key hidden>")
    };
    detail.chars().take(MAX_PROBE_CHARS).collect()
}

/// The readable part of an error body: OpenAI's `{"error": {"message"}}`, `{"error"}`,
/// vLLM's `{"detail"}`, a top-level `{"message"}`, or plain text.
pub(super) fn error_message(body: &str) -> String {
    match serde_json::from_str::<Value>(body) {
        Ok(value) => message_from_json(&value),
        Err(_) => shorten(body.trim()),
    }
}

pub(super) fn message_from_json(value: &Value) -> String {
    let message = match (&value["error"], &value["detail"]) {
        (Value::Object(error), _) => error.get("message").and_then(Value::as_str),
        (Value::String(error), _) => Some(error.as_str()),
        (_, Value::String(detail)) => Some(detail.as_str()),
        // FastAPI validation errors: only `msg` is kept, as `input` echoes the request.
        (_, Value::Array(details)) => {
            let msgs: Vec<&str> = details.iter().filter_map(|d| d["msg"].as_str()).collect();
            return shorten(&msgs.join("; "));
        }
        _ => value["message"].as_str(),
    };
    // A JSON body in an unknown shape is not shown: it may echo the request.
    shorten(message.unwrap_or("no error message"))
}

pub(super) fn shorten(message: &str) -> String {
    if message.chars().count() <= MAX_ERROR_MESSAGE_CHARS {
        return message.to_string();
    }
    let cut: String = message.chars().take(MAX_ERROR_MESSAGE_CHARS).collect();
    format!("{cut}…")
}
