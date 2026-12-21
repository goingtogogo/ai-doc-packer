//! Recorded model replies (spec §10), served below rig so CI runs free and deterministic.
//! A cassette holds only its key and the reply, never the request: it may carry document text.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use chrono::NaiveDate;
use rig_core::http_client::{self, StreamingResponse};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::client::Provider;
use super::sorted_json;
use super::transport::{CallTag, ReplayMissed, Transport, event_stream, stream_events};
use crate::rules::OwnerProfile;

/// The file in a cassette folder that holds its default `as_of` and owner (spec §10).
pub const DEFAULTS_FILE_NAME: &str = "defaults.toml";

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
    /// The folder's defaults file is there but can't be read. Its text is a synthetic
    /// date and owner, so the parse error may be shown.
    #[error("cannot read the cassette folder's {DEFAULTS_FILE_NAME}: {0}")]
    Defaults(String),
}

/// What a cassette is looked up by (spec §10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CassetteKey {
    pub model: String,
    pub prompt_version: Option<String>,
    /// BLAKE3 hex of the rest of the request body rig sends, keys sorted.
    pub input_hash: String,
    /// `ChatRequest::cassette_scope`: what the request alone can't tell apart (the planner
    /// sets a hash of owner, pack and as-of date). Left out of the file when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

impl CassetteKey {
    /// The key of one request body as rig encoded it. `stream` and `stream_options` are
    /// left out of the hash: they say how the reply is read, not what it says.
    pub(crate) fn for_body(tag: &CallTag, body: &[u8]) -> CassetteKey {
        let mut value: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let mut model = String::new();
        if let Value::Object(map) = &mut value {
            if let Some(Value::String(name)) = map.remove("model") {
                model = name;
            }
            map.remove("stream");
            map.remove("stream_options");
        }
        CassetteKey {
            model,
            prompt_version: tag.prompt_version.clone(),
            input_hash: blake3::hash(canonical_json(&value).as_bytes())
                .to_hex()
                .to_string(),
            scope: tag.scope.clone(),
        }
    }

    /// A hash of the whole key: names the cassette in its file name and in errors.
    pub fn hash(&self) -> String {
        let mut key = serde_json::json!({
            "model": self.model,
            "prompt_version": self.prompt_version,
            "input_hash": self.input_hash,
        });
        // Added only when set, so an unscoped key hashes just its three fields.
        if let (Some(scope), Value::Object(map)) = (&self.scope, &mut key) {
            map.insert("scope".into(), Value::String(scope.clone()));
        }
        blake3::hash(canonical_json(&key).as_bytes())
            .to_hex()
            .to_string()
    }

    /// The cassette's file name. Model ids contain `/`, so they can't be used in a path
    /// as they are; the key hash can.
    pub fn file_name(&self) -> String {
        format!("{}.json", self.hash())
    }
}

/// JSON text with keys sorted at every depth, so serde_json's `preserve_order` in one
/// build can't change the hash.
fn canonical_json(value: &Value) -> String {
    sorted_json(value).to_string()
}

/// One file in the cassette folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Cassette {
    #[serde(flatten)]
    key: CassetteKey,
    /// The reply's stream events as the server sent them, `[DONE]` left out.
    events: Vec<Value>,
}

/// What `write_cassette` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Written {
    Saved,
    /// A cassette for this key was already there and was left as it is.
    AlreadyThere,
}

/// Never replaces an existing cassette, so a re-record can't silently change a committed
/// reply. Delete the file to record a key again.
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
    // `persist_noclobber` is atomic and refuses an existing target, so a crash never leaves
    // half a cassette and of two racing writers exactly one wins.
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(io_error)?;
    temp.write_all(text.as_bytes()).map_err(io_error)?;
    match temp.persist_noclobber(&path) {
        Ok(_) => {}
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Ok(Written::AlreadyThere);
        }
        Err(error) => return Err(io_error(error.error)),
    }
    Ok(Written::Saved)
}

/// `Ok(None)` when no cassette exists for the key.
fn read_cassette(dir: &Path, key: &CassetteKey) -> Result<Option<Vec<Value>>, CassetteError> {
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
    Ok(Some(cassette.events))
}

/// Saves each whole reply of `inner` in `dir`. Errors and stopped replies are not saved:
/// a cassette must be a whole reply.
#[derive(Clone)]
pub struct RecordingProvider {
    shared: Arc<Recording>,
}

struct Recording {
    inner: Provider,
    dir: PathBuf,
    // A failed write is not the provider's fault, so the reply is still returned and the
    // failure is kept here for `docpack --record` to check at the end of the run.
    write_errors: Mutex<Vec<CassetteError>>,
    // Replies not saved because their key already had a cassette.
    skipped: Mutex<usize>,
}

impl RecordingProvider {
    /// Records the calls of `inner`, a live or mock provider.
    pub fn new(inner: Provider, dir: impl Into<PathBuf>) -> RecordingProvider {
        RecordingProvider {
            shared: Arc::new(Recording {
                inner,
                dir: dir.into(),
                write_errors: Mutex::new(Vec::new()),
                skipped: Mutex::new(0),
            }),
        }
    }

    /// Replies not saved because their cassette was already there, so `--record` can show a
    /// re-record that changed nothing.
    pub fn skipped(&self) -> usize {
        *self
            .shared
            .skipped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Cassettes that could not be saved so far. Empty means every reply was recorded.
    pub fn take_write_errors(&self) -> Vec<CassetteError> {
        std::mem::take(
            &mut *self
                .shared
                .write_errors
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    pub(crate) fn inner_provider(&self) -> &Provider {
        &self.shared.inner
    }

    pub(crate) fn inner(&self) -> &Transport {
        self.shared.inner.transport()
    }

    /// Saves the reply `bytes` (a whole event stream) under the key of `body`.
    pub(crate) fn save(&self, tag: &CallTag, body: &[u8], bytes: &[u8]) {
        let key = CassetteKey::for_body(tag, body);
        let Some(events) = stream_events(bytes) else {
            // Not an event stream rig could read either: the call fails, nothing to keep.
            return;
        };
        // Sorted, so the file's bytes don't depend on serde_json's `preserve_order`,
        // which the app's build turns on and the CLI's doesn't.
        let events = events.iter().map(sorted_json).collect();
        match write_cassette(&self.shared.dir, &Cassette { key, events }) {
            Ok(Written::Saved) => {}
            Ok(Written::AlreadyThere) => {
                *self
                    .shared
                    .skipped
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) += 1;
            }
            Err(error) => self
                .shared
                .write_errors
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(error),
        }
    }
}

/// Serves replies from `dir` with no network. A request with no cassette fails: replay
/// must never quietly call a model or make up an answer.
#[derive(Clone)]
pub struct ReplayProvider {
    dir: PathBuf,
    misses: Arc<Mutex<Vec<CassetteKey>>>,
}

impl ReplayProvider {
    pub fn new(dir: impl Into<PathBuf>) -> ReplayProvider {
        ReplayProvider {
            dir: dir.into(),
            misses: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Every key with no usable cassette so far, oldest first. `docpack --replay` exits non-zero
    /// if any, so a miss in any step fails the run.
    pub fn misses(&self) -> Vec<CassetteKey> {
        self.misses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The reply saved for the request `body`, as the HTTP reply rig reads.
    pub(crate) fn answer(
        &self,
        tag: &CallTag,
        body: &[u8],
    ) -> http_client::Result<StreamingResponse> {
        let key = CassetteKey::for_body(tag, body);
        let reason = match read_cassette(&self.dir, &key) {
            Ok(Some(events)) => return Ok(event_stream(&events)),
            Ok(None) => "no cassette".to_string(),
            Err(error) => error.to_string(),
        };
        let cassette = key.hash();
        self.misses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(key);
        Err(http_client::Error::permanent(ReplayMissed {
            cassette,
            reason,
        }))
    }
}

/// A cassette folder's default date and owner: requests carry both, so today's date would
/// miss every planner cassette. `--as-of` and `--owner` still win.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReplayDefaults {
    pub as_of: NaiveDate,
    pub owner: OwnerProfile,
}

impl ReplayDefaults {
    /// The defaults stored in `dir`, or `None` when the folder has no defaults file.
    pub fn load(dir: &Path) -> Result<Option<ReplayDefaults>, CassetteError> {
        let text = match std::fs::read_to_string(dir.join(DEFAULTS_FILE_NAME)) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(CassetteError::Defaults(error.to_string())),
        };
        toml::from_str(&text)
            .map(Some)
            .map_err(|error| CassetteError::Defaults(error.to_string()))
    }
}

#[cfg(test)]
mod tests;
