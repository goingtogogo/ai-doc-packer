//! Recorded model replies ("cassettes", spec §10 "In CI"). `RecordingProvider` wraps any
//! provider and saves each reply to a file; `ReplayProvider` serves those files back with
//! no network, so evals in CI are free and deterministic.
//!
//! A cassette is keyed by (model, prompt version, input hash). It holds only that key and
//! the reply: never the request, its headers or the API key. The request is left out on
//! purpose: it is not needed to replay, and it may carry document text or large images.

use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{
    ChatRequest, ChatResponse, JsonSchema, LlmProvider, Message, ProviderError, ToolDef, play_back,
};

/// Why a cassette could not be read or written. Each names the cassette by its key
/// hash only, never by path: messages may end up in logs and traces (spec §11).
#[derive(Debug, thiserror::Error)]
pub enum CassetteError {
    #[error("cannot read or write cassette {cassette}: {source}")]
    Io {
        cassette: String,
        source: std::io::Error,
    },
    #[error("cassette {cassette} is not valid: {source}")]
    Parse {
        cassette: String,
        source: serde_json::Error,
    },
    /// The file's own key differs from the one it was looked up by: it was edited or
    /// copied by hand. Served as a miss rather than as someone else's reply.
    #[error("cassette {cassette} holds a different key than its file name says")]
    KeyMismatch { cassette: String },
}

/// What a cassette is looked up by (spec §10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CassetteKey {
    pub model: String,
    pub prompt_version: Option<String>,
    /// BLAKE3 hex of everything else in the request that changes the reply.
    pub input_hash: String,
}

impl CassetteKey {
    pub fn for_request(request: &ChatRequest) -> CassetteKey {
        CassetteKey {
            model: request.model.clone(),
            prompt_version: request.prompt_version.clone(),
            input_hash: input_hash(request),
        }
    }

    /// A hash of the whole key: names the cassette in its file name and in errors.
    pub fn hash(&self) -> String {
        let json = canonical_json(&serde_json::json!({
            "model": self.model,
            "prompt_version": self.prompt_version,
            "input_hash": self.input_hash,
        }));
        blake3::hash(json.as_bytes()).to_hex().to_string()
    }

    /// The cassette's file name. Model ids contain `/`, so they can't be used in a path
    /// as they are; the key hash can.
    pub fn file_name(&self) -> String {
        format!("{}.json", self.hash())
    }
}

/// The parts of a request that change the reply. Listed by hand rather than hashing the
/// whole `ChatRequest`, so a field added later (like `timeout_secs`, which doesn't change
/// the reply) never silently invalidates every committed cassette. `model` and
/// `prompt_version` are left out because they are key parts of their own.
#[derive(Serialize)]
struct HashedInput<'a> {
    messages: &'a [Message],
    max_tokens: Option<u32>,
    json_schema: &'a Option<JsonSchema>,
    tools: &'a [ToolDef],
    extra: &'a Map<String, Value>,
}

fn input_hash(request: &ChatRequest) -> String {
    let input = HashedInput {
        messages: &request.messages,
        max_tokens: request.max_tokens,
        json_schema: &request.json_schema,
        tools: &request.tools,
        extra: &request.extra,
    };
    // Plain structs always serialize; `Null` is only a fallback that can't happen.
    let value = serde_json::to_value(&input).unwrap_or(Value::Null);
    blake3::hash(canonical_json(&value).as_bytes())
        .to_hex()
        .to_string()
}

/// JSON text with object keys sorted at every depth. A `Map` keeps insertion order when
/// some crate in the build turns on serde_json's `preserve_order`, so the same request
/// could otherwise hash differently in two builds.
fn canonical_json(value: &Value) -> String {
    sorted(value).to_string()
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let by_key: BTreeMap<&String, Value> = map
                .iter()
                .map(|(key, child)| (key, sorted(child)))
                .collect();
            let mut out = Map::new();
            for (key, child) in by_key {
                out.insert(key.clone(), child);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// One file in the cassette folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Cassette {
    #[serde(flatten)]
    key: CassetteKey,
    response: ChatResponse,
}

/// What `write_cassette` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Written {
    Saved,
    /// A cassette for this key was already there and was left as it is.
    AlreadyThere,
}

/// Counts temp files written by this process, so each gets its own name.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Saves a cassette, unless one for the same key exists already: re-recording must never
/// replace a committed reply without anyone noticing. To record a key again, delete its
/// file first.
fn write_cassette(dir: &Path, cassette: &Cassette) -> Result<Written, CassetteError> {
    let name = cassette.key.hash();
    let io_error = |source| CassetteError::Io {
        cassette: name.clone(),
        source,
    };
    let path = dir.join(cassette.key.file_name());
    std::fs::create_dir_all(dir).map_err(io_error)?;
    // Pretty, with a final newline, so committed cassettes diff well.
    let mut text =
        serde_json::to_string_pretty(cassette).map_err(|source| CassetteError::Parse {
            cassette: name.clone(),
            source,
        })?;
    text.push('\n');
    // Write a temp file in the same folder, then publish it with a hard link. Linking is
    // atomic and fails if the target exists, so a crash never leaves a half-written
    // cassette, and when two writers race on one key exactly one wins while the other
    // sees `AlreadyExists`. The temp name is unique per process (pid) and per write
    // (counter), so parallel writers never share a temp file.
    let temp = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    if let Err(source) = std::fs::write(&temp, text) {
        // Best effort: the temp file may not exist, and the write error is what matters.
        let _ = std::fs::remove_file(&temp);
        return Err(io_error(source));
    }
    let linked = std::fs::hard_link(&temp, &path);
    // The temp file is not needed either way: on success the cassette is its own link.
    let _ = std::fs::remove_file(&temp);
    match linked {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Ok(Written::AlreadyThere);
        }
        Err(source) => return Err(io_error(source)),
    }
    Ok(Written::Saved)
}

/// `Ok(None)` when no cassette exists for the key.
fn read_cassette(dir: &Path, key: &CassetteKey) -> Result<Option<ChatResponse>, CassetteError> {
    let name = key.hash();
    let text = match std::fs::read_to_string(dir.join(key.file_name())) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(CassetteError::Io {
                cassette: name,
                source,
            });
        }
    };
    let cassette: Cassette =
        serde_json::from_str(&text).map_err(|source| CassetteError::Parse {
            cassette: name.clone(),
            source,
        })?;
    if cassette.key != *key {
        return Err(CassetteError::KeyMismatch { cassette: name });
    }
    Ok(Some(cassette.response))
}

/// Passes every call to `inner` and saves each complete reply as a cassette in `dir`.
///
/// Only `Ok` replies are saved, and never over an existing cassette. Errors and stopped replies (`Cancelled`) are passed back
/// unsaved: a cassette must be a whole reply, and a timeout is not worth replaying.
pub struct RecordingProvider {
    inner: Box<dyn LlmProvider>,
    dir: PathBuf,
    // `chat()` can only return a `ProviderError`, and a failed write is not the provider's
    // fault, so the reply is still returned and the failure is kept here for the caller
    // (`aidm --record`) to check at the end of the run.
    write_errors: Mutex<Vec<CassetteError>>,
    // Replies not saved because their key already had a cassette.
    skipped: Mutex<usize>,
}

impl RecordingProvider {
    pub fn new(inner: Box<dyn LlmProvider>, dir: impl Into<PathBuf>) -> RecordingProvider {
        RecordingProvider {
            inner,
            dir: dir.into(),
            write_errors: Mutex::new(Vec::new()),
            skipped: Mutex::new(0),
        }
    }

    /// How many replies were not saved because a cassette for their key was already
    /// there. Not an error, but `aidm --record` should report it, so a re-record that
    /// changed nothing is visible.
    pub fn skipped(&self) -> usize {
        *self.skipped.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Cassettes that could not be saved so far. Empty means every reply was recorded.
    pub fn take_write_errors(&self) -> Vec<CassetteError> {
        // A poisoned lock only means another thread panicked mid-call; the list is still
        // usable.
        std::mem::take(
            &mut *self
                .write_errors
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }
}

impl LlmProvider for RecordingProvider {
    /// The wrapped provider's name: the trace should say who really answered.
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn send(
        &self,
        request: &ChatRequest,
        on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<ChatResponse, ProviderError> {
        // `send`, not `chat`: the cassette holds the reply as received, and the shared steps
        // in `chat` run again on replay, so a fix to them also applies to old cassettes.
        let response = self.inner.send(request, on_token)?;
        let cassette = Cassette {
            key: CassetteKey::for_request(request),
            response: response.clone(),
        };
        match write_cassette(&self.dir, &cassette) {
            Ok(Written::Saved) => {}
            Ok(Written::AlreadyThere) => {
                *self.skipped.lock().unwrap_or_else(PoisonError::into_inner) += 1;
            }
            Err(error) => self
                .write_errors
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(error),
        }
        Ok(response)
    }
}

/// Serves replies from the cassettes in `dir`, with no network. A request with no
/// cassette fails (spec §10): a replay run must never quietly call a model or make up
/// an answer.
pub struct ReplayProvider {
    dir: PathBuf,
    misses: Mutex<Vec<CassetteKey>>,
}

impl ReplayProvider {
    pub fn new(dir: impl Into<PathBuf>) -> ReplayProvider {
        ReplayProvider {
            dir: dir.into(),
            misses: Mutex::new(Vec::new()),
        }
    }

    /// Every key that had no usable cassette so far, oldest first.
    ///
    /// The miss is also returned from `chat()` as `ReplayMiss`, and the classify chain
    /// stops on it instead of falling back. `aidm --replay` checks this list too and
    /// exits non-zero if it is not empty, so a miss in any step fails the run.
    pub fn misses(&self) -> Vec<CassetteKey> {
        self.misses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl LlmProvider for ReplayProvider {
    fn name(&self) -> &str {
        "replay"
    }

    fn send(
        &self,
        request: &ChatRequest,
        on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<ChatResponse, ProviderError> {
        let key = CassetteKey::for_request(request);
        let reason = match read_cassette(&self.dir, &key) {
            Ok(Some(response)) => return play_back(response, on_token),
            Ok(None) => "no cassette".to_string(),
            Err(error) => error.to_string(),
        };
        let cassette = key.hash();
        self.misses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(key);
        Err(ProviderError::ReplayMiss { cassette, reason })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{
        ApiKey, FinishReason, MockProvider, MockStep, OpenAiProvider, ToolCall, Usage,
    };
    use serde_json::json;

    fn reply(content: &str) -> ChatResponse {
        ChatResponse {
            content: content.to_string(),
            tool_calls: Vec::new(),
            usage: Usage {
                input_tokens: 20,
                output_tokens: 4,
                estimated: false,
            },
            finish_reason: FinishReason::Stop,
            latency_ms: 150,
            ttft_ms: Some(40),
        }
    }

    fn request(text: &str) -> ChatRequest {
        let mut request = ChatRequest::new("test-model", vec![Message::user(text)]);
        request.prompt_version = Some("classify-v1".to_string());
        request
    }

    fn no_tokens() -> impl FnMut(&str) -> ControlFlow<()> {
        |_| ControlFlow::Continue(())
    }

    fn recorder(steps: Vec<MockStep>, dir: &Path) -> RecordingProvider {
        RecordingProvider::new(Box::new(MockProvider::new(steps)), dir)
    }

    fn files_in(dir: &Path) -> Vec<PathBuf> {
        match std::fs::read_dir(dir) {
            Ok(entries) => entries.map(|entry| entry.unwrap().path()).collect(),
            Err(_) => Vec::new(),
        }
    }

    #[test]
    fn a_recorded_reply_replays_the_same() {
        let dir = tempfile::tempdir().unwrap();
        let mut answer = reply("Plan: copy three files.");
        answer.tool_calls = vec![ToolCall {
            id: "call_1".into(),
            name: "search_index".into(),
            arguments: r#"{"doc_types":["p60"]}"#.into(),
        }];
        let recording = recorder(vec![MockStep::Reply(answer.clone())], dir.path());
        let recorded = recording.chat(&request("hello"), &mut no_tokens()).unwrap();
        assert_eq!(recorded, answer);
        assert!(recording.take_write_errors().is_empty());

        let replay = ReplayProvider::new(dir.path());
        let mut pieces = Vec::new();
        let replayed = replay
            .chat(&request("hello"), &mut |piece| {
                pieces.push(piece.to_string());
                ControlFlow::Continue(())
            })
            .unwrap();
        assert_eq!(replayed, answer);
        assert_eq!(pieces.concat(), answer.content);
        assert!(replay.misses().is_empty());
    }

    #[test]
    fn cassettes_hold_the_raw_reply_and_replay_normalises_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut answer = reply("");
        answer.tool_calls = vec![ToolCall {
            id: "call_1".into(),
            name: "search_index".into(),
            arguments: r#"{"doc_types": ["P60"]}"#.into(),
        }];
        recorder(vec![MockStep::Reply(answer)], dir.path())
            .chat(&request("a"), &mut no_tokens())
            .unwrap();
        let file = dir
            .path()
            .join(CassetteKey::for_request(&request("a")).file_name());
        let text = std::fs::read_to_string(file).unwrap();
        assert!(text.contains("P60"), "{text}");

        let replayed = ReplayProvider::new(dir.path())
            .chat(&request("a"), &mut no_tokens())
            .unwrap();
        assert_eq!(replayed.tool_calls[0].arguments, r#"{"doc_types":["p60"]}"#);
    }

    #[test]
    fn a_request_with_no_cassette_fails_and_is_listed_as_a_miss() {
        let dir = tempfile::tempdir().unwrap();
        let replay = ReplayProvider::new(dir.path());
        let outcome = replay.chat(&request("never recorded"), &mut no_tokens());
        let key = CassetteKey::for_request(&request("never recorded"));
        assert_eq!(
            outcome,
            Err(ProviderError::ReplayMiss {
                cassette: key.hash(),
                reason: "no cassette".into(),
            })
        );
        assert_eq!(
            crate::provider::error_kind(&outcome, false),
            crate::provider::ErrorKind::ReplayMiss
        );
        assert_eq!(
            replay.misses(),
            vec![CassetteKey::for_request(&request("never recorded"))]
        );
    }

    #[test]
    fn errors_and_stopped_replies_are_not_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let recording = recorder(
            vec![MockStep::Timeout, MockStep::Reply(reply("one two three"))],
            dir.path(),
        );
        assert_eq!(
            recording.chat(&request("a"), &mut no_tokens()),
            Err(ProviderError::Timeout)
        );
        let stopped = recording.chat(&request("b"), &mut |_| ControlFlow::Break(()));
        assert!(matches!(stopped, Err(ProviderError::Cancelled { .. })));
        assert!(files_in(dir.path()).is_empty());
    }

    #[test]
    fn replay_can_be_stopped_like_a_live_stream() {
        let dir = tempfile::tempdir().unwrap();
        recorder(vec![MockStep::Reply(reply("one two three"))], dir.path())
            .chat(&request("a"), &mut no_tokens())
            .unwrap();
        let replay = ReplayProvider::new(dir.path());
        let stopped = replay.chat(&request("a"), &mut |_| ControlFlow::Break(()));
        assert!(matches!(stopped, Err(ProviderError::Cancelled { .. })));
        assert!(replay.misses().is_empty());
    }

    #[test]
    fn model_prompt_version_and_input_each_change_the_key() {
        let base = CassetteKey::for_request(&request("hello"));

        let mut other_model = request("hello");
        other_model.model = "other-model".into();
        let mut other_prompt = request("hello");
        other_prompt.prompt_version = Some("classify-v2".into());
        let mut other_budget = request("hello");
        other_budget.max_tokens = Some(500);

        for changed in [other_model, other_prompt, request("hello!"), other_budget] {
            assert_ne!(
                CassetteKey::for_request(&changed).file_name(),
                base.file_name()
            );
        }
    }

    #[test]
    fn timeout_and_the_order_of_extra_fields_do_not_change_the_key() {
        let mut first = request("hello");
        first.extra.insert("a".into(), json!(1));
        first.extra.insert("b".into(), json!({"y": 2, "x": 1}));
        let mut second = request("hello");
        second.extra.insert("b".into(), json!({"x": 1, "y": 2}));
        second.extra.insert("a".into(), json!(1));
        second.timeout_secs = Some(99);
        assert_eq!(
            CassetteKey::for_request(&first),
            CassetteKey::for_request(&second)
        );
    }

    #[test]
    fn canonical_json_sorts_keys_at_every_depth() {
        let value = json!({"b": [{"d": 1, "c": 2}], "a": null});
        assert_eq!(canonical_json(&value), r#"{"a":null,"b":[{"c":2,"d":1}]}"#);
    }

    #[test]
    fn a_cassette_under_the_wrong_name_is_a_miss_not_a_reply() {
        let dir = tempfile::tempdir().unwrap();
        recorder(vec![MockStep::Reply(reply("for a"))], dir.path())
            .chat(&request("a"), &mut no_tokens())
            .unwrap();
        // Copy a's cassette to where b's would be.
        let a_file = dir
            .path()
            .join(CassetteKey::for_request(&request("a")).file_name());
        let b_file = dir
            .path()
            .join(CassetteKey::for_request(&request("b")).file_name());
        std::fs::copy(a_file, b_file).unwrap();

        let replay = ReplayProvider::new(dir.path());
        match replay.chat(&request("b"), &mut no_tokens()) {
            Err(ProviderError::ReplayMiss { reason, .. }) => {
                assert!(reason.contains("different key"), "{reason}")
            }
            other => panic!("expected a miss, got {other:?}"),
        }
        assert_eq!(replay.misses().len(), 1);
    }

    #[test]
    fn errors_name_the_cassette_by_hash_never_by_path() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("private-folder-name");
        std::fs::create_dir(&folder).unwrap();
        let key = CassetteKey::for_request(&request("a"));
        std::fs::write(folder.join(key.file_name()), "not json").unwrap();

        let outcome = ReplayProvider::new(&folder).chat(&request("a"), &mut no_tokens());
        let message = outcome.unwrap_err().to_string();
        assert!(message.contains(&key.hash()), "{message}");
        assert!(message.contains("not valid"), "{message}");
        assert!(!message.contains("private-folder-name"), "{message}");
        assert!(
            !message.contains(&dir.path().display().to_string()),
            "{message}"
        );

        // A failed write too.
        let blocked = dir.path().join("private-blocked");
        std::fs::write(&blocked, "not a folder").unwrap();
        let recording = recorder(vec![MockStep::Reply(reply("hi"))], &blocked);
        recording.chat(&request("a"), &mut no_tokens()).unwrap();
        for error in recording.take_write_errors() {
            let message = error.to_string();
            assert!(message.contains(&key.hash()), "{message}");
            assert!(!message.contains("private-blocked"), "{message}");
        }
    }

    #[test]
    fn re_recording_a_key_keeps_the_existing_cassette_and_counts_it() {
        let dir = tempfile::tempdir().unwrap();
        let recording = recorder(
            vec![
                MockStep::Reply(reply("first answer")),
                MockStep::Reply(reply("second answer")),
            ],
            dir.path(),
        );
        recording.chat(&request("a"), &mut no_tokens()).unwrap();
        assert_eq!(recording.skipped(), 0);
        // The caller still gets the new reply; only the file is left alone.
        let second = recording.chat(&request("a"), &mut no_tokens()).unwrap();
        assert_eq!(second.content, "second answer");
        assert_eq!(recording.skipped(), 1);
        assert!(recording.take_write_errors().is_empty());

        let replayed = ReplayProvider::new(dir.path())
            .chat(&request("a"), &mut no_tokens())
            .unwrap();
        assert_eq!(replayed.content, "first answer");
    }

    #[test]
    fn two_threads_recording_one_key_save_it_once() {
        let dir = tempfile::tempdir().unwrap();
        // Run the race several times: one round may by chance not overlap.
        for round in 0..20 {
            let request = request(&format!("round {round}"));
            let recording = recorder(
                vec![
                    MockStep::Reply(reply("same answer")),
                    MockStep::Reply(reply("same answer")),
                ],
                dir.path(),
            );
            std::thread::scope(|scope| {
                for _ in 0..2 {
                    scope.spawn(|| {
                        recording.chat(&request, &mut no_tokens()).unwrap();
                    });
                }
            });
            assert!(recording.take_write_errors().is_empty());
            assert_eq!(recording.skipped(), 1);
        }
        // Only the 20 cassettes: no temp files left, none half-written.
        let files = files_in(dir.path());
        assert_eq!(files.len(), 20);
        let replay = ReplayProvider::new(dir.path());
        for round in 0..20 {
            let replayed = replay
                .chat(&request(&format!("round {round}")), &mut no_tokens())
                .unwrap();
            assert_eq!(replayed.content, "same answer");
        }
    }

    #[test]
    fn a_saved_cassette_leaves_no_temp_file_behind() {
        let dir = tempfile::tempdir().unwrap();
        recorder(vec![MockStep::Reply(reply("hi"))], dir.path())
            .chat(&request("a"), &mut no_tokens())
            .unwrap();
        let names: Vec<String> = files_in(dir.path())
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec![CassetteKey::for_request(&request("a")).file_name()]
        );
    }

    #[test]
    fn a_failed_write_still_returns_the_reply_and_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        // A file where the cassette folder should be, so the folder can't be created.
        let blocked = dir.path().join("cassettes");
        std::fs::write(&blocked, "not a folder").unwrap();
        let recording = recorder(vec![MockStep::Reply(reply("hi"))], &blocked);
        let response = recording.chat(&request("a"), &mut no_tokens()).unwrap();
        assert_eq!(response.content, "hi");
        assert_eq!(recording.take_write_errors().len(), 1);
        assert!(recording.take_write_errors().is_empty());
    }

    #[test]
    fn recording_keeps_the_wrapped_providers_name() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(recorder(Vec::new(), dir.path()).name(), "mock");
        assert_eq!(ReplayProvider::new(dir.path()).name(), "replay");
    }

    /// Wraps the real HTTP provider (against a local mock server) and checks the
    /// cassette holds neither the key nor any header, nor the request's text.
    #[test]
    fn an_http_cassette_never_holds_the_key_headers_or_request() {
        let mut server = mockito::Server::new();
        let body = concat!(
            r#"data: {"id":"c1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"role":"assistant","content":"p60"},"finish_reason":null}]}"#,
            "\n\n",
            r#"data: {"id":"c1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
            "\n\n",
            r#"data: {"id":"c1","object":"chat.completion.chunk","choices":[],"usage":{"prompt_tokens":12,"completion_tokens":1,"total_tokens":13}}"#,
            "\n\n",
            "data: [DONE]\n\n",
        );
        let mock = server
            .mock("POST", "/v1/chat/completions")
            .match_header("authorization", "Bearer sk-secret-test-key-123")
            .with_header("content-type", "text/event-stream")
            .with_body(body)
            .create();
        let key = ApiKey::new("sk-secret-test-key-123").unwrap();
        let http = OpenAiProvider::new(&format!("{}/v1", server.url()), &key).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let recording = RecordingProvider::new(Box::new(http), dir.path());
        let mut sent = request("Synthetic document text for Alex Example");
        sent.timeout_secs = Some(5);
        let response = recording.chat(&sent, &mut no_tokens()).unwrap();
        mock.assert();
        assert_eq!(response.content, "p60");

        let files = files_in(dir.path());
        assert_eq!(files.len(), 1);
        let text = std::fs::read_to_string(&files[0]).unwrap().to_lowercase();
        for secret in [
            "sk-secret-test-key-123",
            "authorization",
            "bearer",
            "content-type",
            "alex example",
            &server.url().to_lowercase(),
        ] {
            assert!(!text.contains(secret), "cassette contains {secret:?}");
        }

        // And it replays with no server at all.
        drop(server);
        let replayed = ReplayProvider::new(dir.path())
            .chat(&sent, &mut no_tokens())
            .unwrap();
        assert_eq!(replayed, response);
    }

    /// The example cassettes committed in `evals/cassettes/`.
    fn example_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals/cassettes")
    }

    /// The requests and mock replies the example cassettes were recorded from. Synthetic
    /// text only. The model is named `mock-model` so nobody takes them for real replies.
    fn examples() -> Vec<(ChatRequest, ChatResponse)> {
        let mut classify = ChatRequest::new(
            "mock-model",
            vec![
                Message::system("Classify the document. Answer with JSON only."),
                Message::user(
                    "P60 End of Year Certificate. Tax year to 5 April 2025. Employer: Example Ltd. Employee: Alex Example.",
                ),
            ],
        );
        classify.prompt_version = Some("example-classify-v0".into());
        classify.max_tokens = Some(400);
        classify.json_schema = Some(JsonSchema {
            name: "classification".into(),
            schema: json!({"type": "object", "properties": {"doc_type": {"type": "string"}}}),
        });
        let mut classified = reply(
            r#"{"doc_type":"p60","confidence":0.93,"issuer":"Example Ltd","evidence":"Title 'P60 End of Year Certificate'"}"#,
        );
        classified.usage.input_tokens = 61;
        classified.usage.output_tokens = 32;

        let mut plan = ChatRequest::new(
            "mock-model",
            vec![
                Message::system("Build the UK visa pack. Use the tools."),
                Message::user("Find my latest P60."),
            ],
        );
        plan.prompt_version = Some("example-plan-v0".into());
        plan.max_tokens = Some(800);
        plan.tools = vec![ToolDef {
            name: "search_index".into(),
            description: "Find indexed documents.".into(),
            parameters: json!({"type": "object", "properties": {"doc_types": {"type": "array"}}}),
        }];
        let mut planned = reply("");
        planned.finish_reason = FinishReason::ToolCalls;
        planned.tool_calls = vec![ToolCall {
            id: "call_1".into(),
            name: "search_index".into(),
            arguments: r#"{"doc_types":["p60"]}"#.into(),
        }];

        vec![(classify, classified), (plan, planned)]
    }

    fn record_examples(dir: &Path) {
        for (request, response) in examples() {
            let recording = recorder(vec![MockStep::Reply(response)], dir);
            recording.chat(&request, &mut no_tokens()).unwrap();
            assert!(recording.take_write_errors().is_empty());
        }
    }

    /// Rewrites the committed example cassettes. Run by hand after changing `examples()`
    /// or the cassette format: delete the old example files (existing cassettes are kept),
    /// then `cargo test -p aidm-core write_example_cassettes -- --ignored`.
    #[test]
    #[ignore]
    fn write_example_cassettes() {
        record_examples(&example_dir());
    }

    #[test]
    fn the_committed_example_cassettes_replay() {
        let replay = ReplayProvider::new(example_dir());
        for (request, response) in examples() {
            assert_eq!(replay.chat(&request, &mut no_tokens()).unwrap(), response);
        }
        assert!(replay.misses().is_empty());
    }

    /// Recording the examples again gives the same bytes: they really are mock recordings,
    /// and the key hash and file format have not drifted under committed cassettes.
    #[test]
    fn the_committed_example_cassettes_match_a_fresh_mock_recording() {
        let dir = tempfile::tempdir().unwrap();
        record_examples(dir.path());
        for fresh in files_in(dir.path()) {
            let name = fresh.file_name().unwrap();
            let committed = std::fs::read_to_string(example_dir().join(name))
                .unwrap_or_else(|_| panic!("missing example cassette {name:?}"));
            assert_eq!(std::fs::read_to_string(&fresh).unwrap(), committed);
        }
    }
}
