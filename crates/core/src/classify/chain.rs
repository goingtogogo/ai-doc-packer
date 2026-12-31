//! The classify fallback chain (spec §7): primary, one retry or repair, secondary, then the
//! heuristic. A cancel or a replay miss stops it, so CI notices a stale cassette.

use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::db::{DbError, IndexDb};
use crate::pricing::Pricing;
use crate::provider::{ErrorKind, JsonSchema, Message, Provider, ProviderError, RoleConfig};
use crate::telemetry::{TraceContext, traced_chat};
use crate::types::{DocType, DocumentFields};

use super::dates::dates_in;
use super::heuristic::classify_heuristic;

/// The classify prompt. Built into the binary so a missing file can never change what is
/// sent; a new prompt is a new file (`v2.md`) and a new version id.
pub const CLASSIFY_PROMPT: &str = include_str!("../../../../prompts/classify/v3.md");

/// Recorded in every request, trace and cassette key built from `CLASSIFY_PROMPT`.
pub const CLASSIFY_PROMPT_VERSION: &str = "classify-v3";

/// Sent after the model's own invalid reply on the repair retry.
pub const REPAIR_INSTRUCTION: &str = "Your last reply was not valid JSON that matches the \
schema. Reply again with only the JSON object, matching the schema exactly.";

/// How long to wait before retrying the primary after a timeout, HTTP or network error.
/// Long enough to ride out a brief hiccup, short enough that the user barely waits.
pub const DEFAULT_RETRY_BACKOFF: Duration = Duration::from_secs(1);

/// The answer for one document, and where in the chain it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct Classification {
    pub fields: DocumentFields,
    /// 0 primary, 1 retry, 2 secondary, 3 heuristic. The UI shows when it is above 0.
    pub fallback_level: u8,
    /// The model that answered, or `heuristic` at level 3.
    pub model: String,
    /// `classify-v2` for a model answer; `None` at level 3, where no prompt is used.
    pub prompt_version: Option<String>,
    /// The user set `fields.doc_type` by hand. It wins over every model answer, and the
    /// other fields are still the model's.
    pub by_hand: bool,
}

/// Why a document got no classification. The provider error is the `source`, not the
/// message, because its HTTP text may quote the request.
#[derive(Debug, thiserror::Error)]
pub enum ClassifyError {
    /// The user stopped the call. Nothing is stored except the call's trace row.
    #[error("classification cancelled by the user")]
    Cancelled,
    /// A `--replay` run had no cassette for a classify call: the cassettes are stale.
    #[error("replay has no cassette for a classify call")]
    ReplayMiss(#[source] ProviderError),
    #[error(transparent)]
    Db(#[from] DbError),
}

/// What classification needs: the provider and the two model configs of the chain.
pub struct Classifier<'a> {
    pub provider: &'a Provider,
    /// The classify role's config (`ProviderConfig::classify`).
    pub primary: &'a RoleConfig,
    /// The fallback model (`ProviderConfig::secondary`).
    pub secondary: &'a RoleConfig,
    pub pricing: &'a Pricing,
    /// Wait before the level-1 retry after a provider error. Tests set it to zero.
    pub retry_backoff: Duration,
}

/// How one model hop ended, when the chain may go on.
enum Hop {
    Answered(DocumentFields),
    Failed {
        kind: ErrorKind,
        /// The reply's text when one arrived (invalid JSON or cut off), for the repair.
        reply: Option<String>,
    },
}

impl Classifier<'_> {
    /// Classifies one document and stores the result under `hash`; a hand-set type stays.
    /// `file_name` is only for the heuristic and is never sent to the model.
    pub fn classify(
        &self,
        db: &IndexDb,
        hash: &str,
        file_name: &str,
        text: &str,
        trace: &TraceContext,
        on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<Classification, ClassifyError> {
        let classification = self.run_chain(db, file_name, text, trace, on_token)?;
        db.store_classification(hash, &classification)?;
        Ok(db.with_user_type(hash, classification)?)
    }

    fn run_chain(
        &self,
        db: &IndexDb,
        file_name: &str,
        text: &str,
        trace: &TraceContext,
        on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<Classification, ClassifyError> {
        let sent = match self.primary.max_text_chars {
            Some(limit) => first_chars(text, limit),
            None => text,
        };
        let dates = dates_in(sent);
        let messages = vec![
            Message::system(CLASSIFY_PROMPT),
            Message::user(message_with_dates(sent, &dates)),
        ];

        // Level 0: the primary model.
        let level_0 = trace.clone().with_fallback_level(0);
        let (kind, reply) =
            match self.hop(db, self.primary, &messages, &dates, &level_0, on_token)? {
                Hop::Answered(fields) => return Ok(model_answer(fields, 0, self.primary)),
                Hop::Failed { kind, reply } => (kind, reply),
            };

        // Level 1: one retry of the primary, unless the reply was cut off.
        let retry = match (kind, reply) {
            (ErrorKind::Length, _) => None,
            (ErrorKind::InvalidJson, Some(reply)) if !reply.is_empty() => {
                let mut repair = messages.clone();
                repair.push(Message::assistant(reply, Vec::new()));
                repair.push(Message::user(REPAIR_INSTRUCTION));
                Some(repair)
            }
            // An empty invalid reply has nothing to show the model: ask again as before.
            (ErrorKind::InvalidJson, _) => Some(messages.clone()),
            // Timeout, HTTP or network: the same request, after a pause.
            _ => {
                // Stop ends the pause; the retry is then refused as cancelled, not sent.
                self.provider.sleep_unless_stopped(self.retry_backoff);
                Some(messages.clone())
            }
        };
        if let Some(retry) = retry {
            let level_1 = trace.clone().with_fallback_level(1);
            if let Hop::Answered(fields) =
                self.hop(db, self.primary, &retry, &dates, &level_1, on_token)?
            {
                return Ok(model_answer(fields, 1, self.primary));
            }
        }

        // Level 2: the secondary model, with the original request. No repair here: the
        // chain allows one repair, and the heuristic is the next safety net.
        let level_2 = trace.clone().with_fallback_level(2);
        if let Hop::Answered(fields) =
            self.hop(db, self.secondary, &messages, &dates, &level_2, on_token)?
        {
            return Ok(model_answer(fields, 2, self.secondary));
        }

        // A guess saved now would keep the file from being labelled on the next run.
        if self.provider.is_stopped() {
            return Err(ClassifyError::Cancelled);
        }

        // Level 3: the heuristic classifier. Traced too, so fallback rates show in traces.
        let started = Instant::now();
        let fields = classify_heuristic(file_name, text);
        let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let record = trace
            .clone()
            .with_fallback_level(3)
            .heuristic_record(latency_ms);
        db.insert_trace(&record)?;
        Ok(Classification {
            fields,
            fallback_level: 3,
            model: record.model,
            prompt_version: None,
            by_hand: false,
        })
    }

    /// One model call. A cancel or replay miss is an error so the chain stops; any other
    /// failure is `Hop::Failed` and the chain goes on.
    fn hop(
        &self,
        db: &IndexDb,
        role: &RoleConfig,
        messages: &[Message],
        dates: &[NaiveDate],
        context: &TraceContext,
        on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<Hop, ClassifyError> {
        let mut request = role.request(messages.to_vec());
        request.json_schema = Some(classification_schema(dates));
        request.prompt_version = Some(CLASSIFY_PROMPT_VERSION.to_string());

        let (outcome, mut record) =
            traced_chat(self.provider, &request, on_token, context, self.pricing);

        let hop = match outcome {
            Err(ProviderError::Cancelled { .. }) => Err(ClassifyError::Cancelled),
            Err(error @ ProviderError::ReplayMiss { .. }) => Err(ClassifyError::ReplayMiss(error)),
            Err(_) => Ok(Hop::Failed {
                kind: record.error_kind,
                reply: None,
            }),
            // Cut off (`length`) or not JSON at all (`invalid_json`), as labelled already.
            Ok(response) if record.error_kind != ErrorKind::Ok => Ok(Hop::Failed {
                kind: record.error_kind,
                reply: Some(response.content),
            }),
            Ok(response) => match parse_fields(&response.content) {
                Some(fields) => Ok(Hop::Answered(fields)),
                None => {
                    // JSON, but not the schema's shape: `error_kind` only checks that the
                    // text parses, so the label is ours to set.
                    record.error_kind = ErrorKind::InvalidJson;
                    Ok(Hop::Failed {
                        kind: ErrorKind::InvalidJson,
                        reply: Some(response.content),
                    })
                }
            },
        };
        // Stored before returning, so a cancelled or missed call is traced too.
        db.insert_trace(&record)?;
        hop
    }
}

fn first_chars(text: &str, limit: usize) -> &str {
    match text.char_indices().nth(limit) {
        Some((end, _)) => &text[..end],
        None => text,
    }
}

fn message_with_dates(text: &str, dates: &[NaiveDate]) -> String {
    if dates.is_empty() {
        return text.to_string();
    }
    let dates: Vec<String> = dates.iter().map(NaiveDate::to_string).collect();
    format!(
        "{text}\n\n---\nDates found in this document: {}",
        dates.join(", ")
    )
}

fn model_answer(fields: DocumentFields, level: u8, role: &RoleConfig) -> Classification {
    Classification {
        fields,
        fallback_level: level,
        model: role.model.clone(),
        prompt_version: Some(CLASSIFY_PROMPT_VERSION.to_string()),
        by_hand: false,
    }
}

/// Reads a reply into the §7.3 fields. `None` when it does not fit: wrong shape, an
/// unknown `doc_type`, a malformed date, or a confidence outside 0 to 1.
fn parse_fields(content: &str) -> Option<DocumentFields> {
    let reply: WireReply = serde_json::from_str(content).ok()?;
    if !(0.0..=1.0).contains(&reply.confidence) {
        return None;
    }
    Some(DocumentFields {
        doc_type: reply.doc_type,
        confidence: reply.confidence,
        person_name: reply.person_name,
        issue_date: reply.issue_date,
        expiry_date: reply.expiry_date,
        period_start: reply.period_start,
        period_end: reply.period_end,
        issuer: reply.issuer,
        evidence: reply.evidence,
    })
}

/// The §7.3 reply, checked locally in case a server ignores `strict`. `deserialize_with`
/// turns off serde's missing-`Option` default, so every key must be present.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireReply {
    doc_type: DocType,
    confidence: f64,
    #[serde(deserialize_with = "Option::deserialize")]
    person_name: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    issue_date: Option<NaiveDate>,
    #[serde(deserialize_with = "Option::deserialize")]
    expiry_date: Option<NaiveDate>,
    #[serde(deserialize_with = "Option::deserialize")]
    period_start: Option<NaiveDate>,
    #[serde(deserialize_with = "Option::deserialize")]
    period_end: Option<NaiveDate>,
    #[serde(deserialize_with = "Option::deserialize")]
    issuer: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    evidence: Option<String>,
}

/// The strict `response_format` schema that passed in the provider spike. `doc_type`
/// comes from `DocType::ALL`, so it can't drift from the enum.
pub fn classification_schema(dates: &[NaiveDate]) -> JsonSchema {
    let doc_types: Vec<&str> = DocType::ALL.iter().map(|t| t.as_str()).collect();
    let text_or_null = json!({ "type": ["string", "null"] });
    let mut date_or_null = json!({ "type": ["string", "null"], "description": "YYYY-MM-DD" });
    // No date found may mean an odd format, so then any date is allowed.
    if !dates.is_empty() {
        let mut allowed: Vec<Value> = dates.iter().map(|date| json!(date)).collect();
        allowed.push(Value::Null);
        date_or_null["enum"] = Value::Array(allowed);
    }
    let schema: Value = json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "doc_type", "confidence", "person_name", "issue_date", "expiry_date",
            "period_start", "period_end", "issuer", "evidence"
        ],
        "properties": {
            "doc_type": { "type": "string", "enum": doc_types },
            "confidence": { "type": "number", "minimum": 0, "maximum": 1 },
            "person_name": text_or_null,
            "issue_date": date_or_null,
            "expiry_date": date_or_null,
            "period_start": date_or_null,
            "period_end": date_or_null,
            "issuer": text_or_null,
            "evidence": { "type": "string" }
        }
    });
    JsonSchema {
        name: "classification".to_string(),
        schema,
    }
}

#[cfg(test)]
mod tests;
