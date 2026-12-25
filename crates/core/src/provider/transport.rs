//! What rig sends HTTP through (ADR 0007). Mock, record and replay sit where the live
//! client would, so rig handles requests the same way in tests.

use std::future::Future;

use futures_util::StreamExt;
use rig_core::http_client::{
    self, Bytes, HttpClientExt, LazyBody, MultipartForm, Request, Response, StreamingResponse,
};
use rig_reqwest::ReqwestClient;
use serde_json::Value;

use super::cassette::{RecordingProvider, ReplayProvider};
use super::mock::MockProvider;

/// Where a `Provider`'s calls go.
#[derive(Clone)]
pub(crate) enum Transport {
    Live,
    Mock(MockProvider),
    Replay(ReplayProvider),
    Record(RecordingProvider),
}

/// What a cassette key needs that the request body does not hold (spec §10).
#[derive(Debug, Clone, Default)]
pub(crate) struct CallTag {
    pub prompt_version: Option<String>,
    pub scope: Option<String>,
}

/// The transport for one call: rig gets a fresh one per call, with that call's tag.
#[derive(Clone)]
pub(crate) struct CallTransport {
    pub transport: Transport,
    /// Used by `Live`, and by `Record` when it records a live run.
    pub live: ReqwestClient,
    pub tag: CallTag,
}

/// The error a transport returns for a mode it does not serve.
#[derive(Debug, thiserror::Error)]
#[error("this transport only serves streamed calls")]
struct StreamedOnly;

/// A scripted `MockStep::Timeout`: mapped to `ProviderError::Timeout` by the client.
#[derive(Debug, thiserror::Error)]
#[error("the mock timed out")]
pub(crate) struct MockTimeout;

/// A replay with no usable cassette: mapped to `ProviderError::ReplayMiss` by the client.
#[derive(Debug, thiserror::Error)]
#[error("replay: {reason} for cassette {cassette}")]
pub(crate) struct ReplayMissed {
    pub cassette: String,
    pub reason: String,
}

impl HttpClientExt for CallTransport {
    fn send(
        &self,
        req: Request<Bytes>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody>>> + Send + 'static {
        let live = self.live.clone();
        let is_live = matches!(self.transport, Transport::Live);
        async move {
            if is_live {
                live.send(req).await
            } else {
                Err(http_client::Error::permanent(StreamedOnly))
            }
        }
    }

    fn send_multipart(
        &self,
        req: Request<MultipartForm>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody>>> + Send + 'static {
        let live = self.live.clone();
        let is_live = matches!(self.transport, Transport::Live);
        async move {
            if is_live {
                live.send_multipart(req).await
            } else {
                Err(http_client::Error::permanent(StreamedOnly))
            }
        }
    }

    fn send_streaming(
        &self,
        req: Request<Bytes>,
    ) -> impl Future<Output = http_client::Result<StreamingResponse>> + Send {
        let call = self.clone();
        let req = req.map(|body| old_shape(&body));
        async move {
            match &call.transport {
                Transport::Live => call.live.send_streaming(req).await,
                Transport::Mock(mock) => mock.answer(req.body()),
                Transport::Replay(replay) => replay.answer(&call.tag, req.body()),
                Transport::Record(recording) => {
                    let body = req.body().clone();
                    let reply = match recording.inner() {
                        Transport::Live => call.live.send_streaming(req).await?,
                        Transport::Mock(mock) => mock.answer(&body)?,
                        // `RecordingProvider::new` only takes a live or mock provider.
                        Transport::Replay(_) | Transport::Record(_) => {
                            return Err(http_client::Error::permanent(StreamedOnly));
                        }
                    };
                    let (parts, stream) = reply.into_parts();
                    let teed = Teed {
                        inner: stream,
                        bytes: Vec::new(),
                        save: Some((recording.clone(), call.tag.clone(), body)),
                    };
                    let stream: http_client::BoxedStream = Box::pin(teed);
                    Ok(Response::from_parts(parts, stream))
                }
            }
        }
    }
}

/// `body` in the shape the old client sent, which Nebius accepted live (#113): system text
/// as a plain string, images with no `detail`, and `null` content on tool-call turns.
pub(crate) fn old_shape(body: &[u8]) -> Bytes {
    let Ok(mut json) = serde_json::from_slice::<Value>(body) else {
        return Bytes::copy_from_slice(body);
    };
    let messages = json.get_mut("messages").and_then(Value::as_array_mut);
    for message in messages.into_iter().flatten() {
        // A turn that is only tool calls: `null` content, as OpenAI itself sends it.
        if let Some(turn) = message.as_object_mut()
            && turn.contains_key("tool_calls")
            && !turn.contains_key("content")
        {
            turn.insert("content".to_string(), Value::Null);
        }
        let is_system = message["role"] == "system";
        let Some(parts) = message.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        for part in parts.iter_mut() {
            if let Some(image) = part.get_mut("image_url").and_then(Value::as_object_mut) {
                image.remove("detail");
            }
        }
        let texts: Option<Vec<&str>> = parts.iter().map(|part| part["text"].as_str()).collect();
        if let (true, Some(texts)) = (is_system, texts) {
            message["content"] = Value::String(texts.concat());
        }
    }
    match serde_json::to_vec(&json) {
        Ok(bytes) => Bytes::from(bytes),
        Err(_) => Bytes::copy_from_slice(body),
    }
}

/// Passes a reply through to rig, and saves it as a cassette once its `[DONE]` arrives.
/// A reply that is stopped, cut off or fails never gets there, so it is never saved.
struct Teed {
    inner: http_client::BoxedStream,
    bytes: Vec<u8>,
    save: Option<(RecordingProvider, CallTag, Bytes)>,
}

impl futures_util::Stream for Teed {
    type Item = http_client::Result<Bytes>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let polled = self.inner.poll_next_unpin(cx);
        if let std::task::Poll::Ready(Some(Ok(chunk))) = &polled {
            self.bytes.extend_from_slice(chunk);
            if stream_events_done(&self.bytes)
                && let Some((recording, tag, body)) = self.save.take()
            {
                recording.save(&tag, &body, &self.bytes);
            }
        }
        polled
    }
}

/// Whether an event stream has reached its `[DONE]` event.
fn stream_events_done(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    text.lines().any(|line| line.trim() == "data: [DONE]")
}

/// A 200 event stream of `events`, one `data:` line each then `[DONE]`, in separate chunks
/// so a reader can stop between them.
pub(crate) fn event_stream(events: &[Value]) -> StreamingResponse {
    let mut chunks: Vec<http_client::Result<Bytes>> = events
        .iter()
        .map(|event| Ok(Bytes::from(format!("data: {event}\n\n"))))
        .collect();
    chunks.push(Ok(Bytes::from_static(b"data: [DONE]\n\n")));
    event_stream_reply(Box::pin(futures_util::stream::iter(chunks)))
}

/// A 200 event stream that never sends anything and never ends.
pub(crate) fn silent_stream() -> StreamingResponse {
    event_stream_reply(Box::pin(futures_util::stream::pending()))
}

fn event_stream_reply(stream: http_client::BoxedStream) -> StreamingResponse {
    let mut reply = Response::new(stream);
    reply.headers_mut().insert(
        "content-type",
        http_client::HeaderValue::from_static("text/event-stream"),
    );
    reply
}

/// The JSON events of an event stream, without `[DONE]`. `None` if any event is not JSON.
pub(crate) fn stream_events(bytes: &[u8]) -> Option<Vec<Value>> {
    let text = String::from_utf8_lossy(bytes).replace("\r\n", "\n");
    let mut events = Vec::new();
    for block in text.split("\n\n") {
        for line in block.lines() {
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data == "[DONE]" {
                continue;
            }
            events.push(serde_json::from_str(data).ok()?);
        }
    }
    Some(events)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn events_read_back_as_they_were_written() {
        let events = vec![json!({"a": 1}), json!({"b": [2]})];
        let reply = event_stream(&events);
        let body = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(async {
                let mut stream = reply.into_body();
                let mut bytes = Vec::new();
                while let Some(chunk) = stream.next().await {
                    bytes.extend_from_slice(&chunk.unwrap());
                }
                bytes
            });
        assert_eq!(stream_events(&body), Some(events));
    }

    #[test]
    fn crlf_line_ends_are_read() {
        let body = b"data: {\"a\":1}\r\n\r\ndata: [DONE]\r\n\r\n";
        assert_eq!(stream_events(body), Some(vec![json!({"a": 1})]));
    }

    #[test]
    fn an_event_that_is_not_json_spoils_the_stream() {
        assert_eq!(stream_events(b"data: nope\n\n"), None);
    }
}
