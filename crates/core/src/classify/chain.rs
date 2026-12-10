//! Model-backed classification with the fallback chain (spec §7.3, §7 "Fallback chain").
//!
//! One document goes through at most four hops, each traced with its `fallback_level`:
//!
//! 0. the primary model (the `classify` role);
//! 1. one retry of the primary: after invalid JSON, a repair request that shows the model
//!    its own reply; after a timeout, HTTP or network error, the same request after a
//!    short backoff. A reply cut off at `max_tokens` skips this hop, since the same budget
//!    would cut it off again;
//! 2. the secondary model, a different model family;
//! 3. the heuristic classifier (no network).
//!
//! Two failures stop the chain instead of moving down it. A user cancel never retries or
//! falls back: the user asked to stop. A replay miss fails the run, so CI notices a stale
//! cassette instead of quietly scoring the heuristic's answers.

use std::ops::ControlFlow;
use std::thread;
use std::time::{Duration, Instant};

use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::db::{DbError, IndexDb};
use crate::pricing::Pricing;
use crate::provider::{ErrorKind, JsonSchema, LlmProvider, Message, ProviderError, RoleConfig};
use crate::telemetry::{TraceContext, traced_chat};
use crate::types::{DocType, DocumentFields};

use super::heuristic::classify_heuristic;

/// The classify prompt. Built into the binary so a missing file can never change what is
/// sent; a new prompt is a new file (`v2.md`) and a new version id.
pub const CLASSIFY_PROMPT: &str = include_str!("../../../../prompts/classify/v1.md");

/// Recorded in every request, trace and cassette key built from `CLASSIFY_PROMPT`.
pub const CLASSIFY_PROMPT_VERSION: &str = "classify-v1";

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
    /// `classify-v1` for a model answer; `None` at level 3, where no prompt is used.
    pub prompt_version: Option<String>,
}

/// Why a document got no classification. Never holds document text or a provider's error
/// text: the provider error is the `source`, not part of the message, because its HTTP
/// text may quote the request.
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
    pub provider: &'a dyn LlmProvider,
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
    /// Classifies one document and stores the result under the file's `hash`.
    ///
    /// `file_name` is the file's name without its folder; only the heuristic uses it, and
    /// it is never sent to the model. `text` is the extracted text, sent to the model.
    /// Every hop's trace row is stored in `db`, including the one that failed or was
    /// cancelled. `on_token` is the stop button: returning `Break` cancels the call.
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
        Ok(classification)
    }

    fn run_chain(
        &self,
        db: &IndexDb,
        file_name: &str,
        text: &str,
        trace: &TraceContext,
        on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<Classification, ClassifyError> {
        let messages = vec![Message::system(CLASSIFY_PROMPT), Message::user(text)];

        // Level 0: the primary model.
        let level_0 = trace.clone().with_fallback_level(0);
        let (kind, reply) = match self.hop(db, self.primary, &messages, &level_0, on_token)? {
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
                thread::sleep(self.retry_backoff);
                Some(messages.clone())
            }
        };
        if let Some(retry) = retry {
            let level_1 = trace.clone().with_fallback_level(1);
            if let Hop::Answered(fields) = self.hop(db, self.primary, &retry, &level_1, on_token)? {
                return Ok(model_answer(fields, 1, self.primary));
            }
        }

        // Level 2: the secondary model, with the original request. No repair here: the
        // chain allows one repair, and the heuristic is the next safety net.
        let level_2 = trace.clone().with_fallback_level(2);
        if let Hop::Answered(fields) =
            self.hop(db, self.secondary, &messages, &level_2, on_token)?
        {
            return Ok(model_answer(fields, 2, self.secondary));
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
        })
    }

    /// One model call: sends `messages` to `role` with the schema, stores the trace row,
    /// and checks the reply. A cancel or a replay miss is returned as an error so the
    /// chain stops; every other failure is a `Hop::Failed` and the chain goes on.
    fn hop(
        &self,
        db: &IndexDb,
        role: &RoleConfig,
        messages: &[Message],
        context: &TraceContext,
        on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<Hop, ClassifyError> {
        let mut request = role.request(messages.to_vec());
        request.json_schema = Some(classification_schema());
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

fn model_answer(fields: DocumentFields, level: u8, role: &RoleConfig) -> Classification {
    Classification {
        fields,
        fallback_level: level,
        model: role.model.clone(),
        prompt_version: Some(CLASSIFY_PROMPT_VERSION.to_string()),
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

/// The model's reply exactly as the §7.3 schema allows it, checked locally in case a
/// server ignores `strict`. A key the schema does not know is an error, and so is a
/// missing key: serde normally reads a missing `Option` as `None`, but naming a
/// `deserialize_with` function on a field turns that default off, so each key must be
/// present (its value may still be `null`).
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

/// The strict JSON schema sent as `response_format` (spec §7.3). The shape that passed
/// live in the provider spike (`spikes/provider/classification.schema.json`): every key
/// required, no extra keys, `null` allowed where a field may be missing. The `doc_type`
/// list comes from `DocType::ALL`, so it cannot drift from the Rust enum.
pub fn classification_schema() -> JsonSchema {
    let doc_types: Vec<&str> = DocType::ALL.iter().map(|t| t.as_str()).collect();
    let text_or_null = json!({ "type": ["string", "null"] });
    let date_or_null = json!({ "type": ["string", "null"], "description": "YYYY-MM-DD" });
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
mod tests {
    use super::*;
    use crate::provider::RecordingProvider;
    use crate::provider::{
        ChatRequest, ChatResponse, ContentPart, FinishReason, MockProvider, MockStep, ModelRole,
        ReplayProvider, Role, Usage,
    };
    use crate::telemetry::{HEURISTIC, Step, TraceRecord};

    const P60_TEXT: &str = "P60 End of Year Certificate\nTax year to 5 April 2025\n\
        Employee: Alex Example\nEmployer: Example Ltd";

    const GOOD: &str = r#"{"doc_type": "p60", "confidence": 0.93,
        "person_name": "Alex Example", "issue_date": "2025-05-20", "expiry_date": null,
        "period_start": "2024-04-06", "period_end": "2025-04-05", "issuer": "Example Ltd",
        "evidence": "Title 'P60 End of Year Certificate'"}"#;

    fn reply(content: &str, finish_reason: FinishReason) -> MockStep {
        MockStep::Reply(ChatResponse {
            content: content.into(),
            tool_calls: Vec::new(),
            usage: Usage {
                input_tokens: 300,
                output_tokens: 150,
                estimated: false,
            },
            finish_reason,
            latency_ms: 20,
            ttft_ms: Some(4),
        })
    }

    fn ok(content: &str) -> MockStep {
        reply(content, FinishReason::Stop)
    }

    fn http(status: u16) -> MockStep {
        MockStep::Http {
            status,
            message: "server text".into(),
        }
    }

    /// The database, configs and pricing a chain test needs.
    struct Setup {
        db: IndexDb,
        primary: RoleConfig,
        secondary: RoleConfig,
        pricing: Pricing,
    }

    impl Setup {
        fn new() -> Setup {
            Setup {
                db: IndexDb::open_in_memory().unwrap(),
                primary: RoleConfig::default_for(ModelRole::Classify),
                secondary: RoleConfig::default_secondary(),
                pricing: Pricing::bundled().unwrap(),
            }
        }

        fn run_with(
            &self,
            provider: &dyn LlmProvider,
            on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
        ) -> Result<Classification, ClassifyError> {
            let classifier = Classifier {
                provider,
                primary: &self.primary,
                secondary: &self.secondary,
                pricing: &self.pricing,
                retry_backoff: Duration::ZERO,
            };
            let trace = TraceContext::new_run(Step::Classify);
            classifier.classify(&self.db, "h1", "p60-2025.pdf", P60_TEXT, &trace, on_token)
        }

        fn run(&self, provider: &MockProvider) -> Result<Classification, ClassifyError> {
            self.run_with(provider, &mut |_| ControlFlow::Continue(()))
        }

        fn traces(&self) -> Vec<TraceRecord> {
            self.db.traces().unwrap().traces
        }

        /// (fallback_level, error_kind) of every stored trace, oldest first.
        fn hops(&self) -> Vec<(u8, ErrorKind)> {
            self.traces()
                .iter()
                .map(|t| (t.fallback_level, t.error_kind))
                .collect()
        }
    }

    fn text_of(message: &Message) -> String {
        match &message.content[..] {
            [ContentPart::Text { text }] => text.clone(),
            other => panic!("expected one text part, got {other:?}"),
        }
    }

    fn expected_good() -> DocumentFields {
        DocumentFields {
            doc_type: DocType::P60,
            confidence: 0.93,
            person_name: Some("Alex Example".into()),
            issue_date: NaiveDate::from_ymd_opt(2025, 5, 20),
            expiry_date: None,
            period_start: NaiveDate::from_ymd_opt(2024, 4, 6),
            period_end: NaiveDate::from_ymd_opt(2025, 4, 5),
            issuer: Some("Example Ltd".into()),
            evidence: Some("Title 'P60 End of Year Certificate'".into()),
        }
    }

    #[test]
    fn level_0_the_primary_answers_with_the_prompt_file_and_schema() {
        let setup = Setup::new();
        let provider = MockProvider::new(vec![ok(GOOD)]);

        let result = setup.run(&provider).unwrap();

        assert_eq!(result.fields, expected_good());
        assert_eq!(result.fallback_level, 0);
        assert_eq!(result.model, setup.primary.model);
        assert_eq!(result.prompt_version.as_deref(), Some("classify-v1"));
        assert_eq!(setup.db.classification("h1").unwrap(), Some(result));

        let requests = provider.requests();
        assert_eq!(requests.len(), 1);
        let request: &ChatRequest = &requests[0];
        assert_eq!(request.model, setup.primary.model);
        assert_eq!(request.prompt_version.as_deref(), Some("classify-v1"));
        assert_eq!(request.json_schema, Some(classification_schema()));
        assert_eq!(request.messages[0].role, Role::System);
        assert_eq!(text_of(&request.messages[0]), CLASSIFY_PROMPT);
        // The document text is sent; the file name is not.
        assert_eq!(text_of(&request.messages[1]), P60_TEXT);
        assert!(!format!("{request:?}").contains("p60-2025.pdf"));

        assert_eq!(setup.hops(), [(0, ErrorKind::Ok)]);
        assert_eq!(setup.traces()[0].step, Step::Classify);
    }

    #[test]
    fn level_1_invalid_json_gets_one_repair_that_shows_the_bad_reply() {
        let setup = Setup::new();
        let provider = MockProvider::new(vec![ok("Sure! {\"doc_type\": "), ok(GOOD)]);

        let result = setup.run(&provider).unwrap();

        assert_eq!(result.fallback_level, 1);
        assert_eq!(result.model, setup.primary.model);
        let requests = provider.requests();
        let repair = &requests[1];
        assert_eq!(repair.model, setup.primary.model);
        assert_eq!(repair.messages.len(), 4);
        assert_eq!(repair.messages[2].role, Role::Assistant);
        assert_eq!(text_of(&repair.messages[2]), "Sure! {\"doc_type\": ");
        assert_eq!(text_of(&repair.messages[3]), REPAIR_INSTRUCTION);
        assert_eq!(
            setup.hops(),
            [(0, ErrorKind::InvalidJson), (1, ErrorKind::Ok)]
        );
        assert_eq!(provider.remaining(), 0);
    }

    #[test]
    fn json_of_the_wrong_shape_is_relabelled_invalid_json_and_repaired() {
        let out_of_range = GOOD.replace("0.93", "1.5");
        let unknown_type = GOOD.replace("\"p60\"", "\"library_card\"");
        let missing_key = GOOD.replace("\"expiry_date\": null,", "");
        let extra_key = GOOD.replace(
            "\"expiry_date\": null,",
            "\"expiry_date\": null, \"notes\": \"x\",",
        );
        assert_ne!(missing_key, GOOD);
        assert_ne!(extra_key, GOOD);
        for bad in [
            r#"{"foo": 1}"#,
            out_of_range.as_str(),
            unknown_type.as_str(),
            missing_key.as_str(),
            extra_key.as_str(),
        ] {
            let setup = Setup::new();
            let provider = MockProvider::new(vec![ok(bad), ok(GOOD)]);
            let result = setup.run(&provider).unwrap();
            assert_eq!(result.fallback_level, 1, "{bad}");
            assert_eq!(
                setup.hops(),
                [(0, ErrorKind::InvalidJson), (1, ErrorKind::Ok)],
                "{bad}"
            );
        }
    }

    #[test]
    fn level_1_a_timeout_retries_the_same_request() {
        let setup = Setup::new();
        let provider = MockProvider::new(vec![MockStep::Timeout, ok(GOOD)]);

        let result = setup.run(&provider).unwrap();

        assert_eq!(result.fallback_level, 1);
        let requests = provider.requests();
        assert_eq!(requests[1], requests[0]);
        assert_eq!(setup.hops(), [(0, ErrorKind::Timeout), (1, ErrorKind::Ok)]);
        assert_eq!(provider.remaining(), 0);
    }

    #[test]
    fn level_2_a_cut_off_reply_skips_the_retry_and_goes_to_the_secondary() {
        let setup = Setup::new();
        let provider = MockProvider::new(vec![
            reply("{\"doc_type\": \"p6", FinishReason::Length),
            ok(GOOD),
        ]);

        let result = setup.run(&provider).unwrap();

        assert_eq!(result.fallback_level, 2);
        assert_eq!(result.model, setup.secondary.model);
        let requests = provider.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].model, setup.secondary.model);
        // The secondary's own settings, thinking off included, and the original messages.
        assert_eq!(requests[1].extra, setup.secondary.extra);
        assert_eq!(requests[1].messages, requests[0].messages);
        // Traced as a budget problem, not as bad JSON.
        assert_eq!(setup.hops(), [(0, ErrorKind::Length), (2, ErrorKind::Ok)]);
        assert_eq!(provider.remaining(), 0);
    }

    #[test]
    fn level_2_the_secondary_answers_after_the_primary_and_its_retry_fail() {
        let setup = Setup::new();
        let provider = MockProvider::new(vec![http(503), MockStep::Timeout, ok(GOOD)]);

        let result = setup.run(&provider).unwrap();

        assert_eq!(result.fallback_level, 2);
        assert_eq!(result.fields, expected_good());
        assert_eq!(
            setup.hops(),
            [
                (0, ErrorKind::Http5xx),
                (1, ErrorKind::Timeout),
                (2, ErrorKind::Ok)
            ]
        );
        assert_eq!(provider.remaining(), 0);
    }

    #[test]
    fn level_3_the_heuristic_answers_when_every_model_fails() {
        let setup = Setup::new();
        let provider = MockProvider::new(vec![
            http(503),
            MockStep::Network {
                message: "offline".into(),
            },
            MockStep::Timeout,
        ]);

        let result = setup.run(&provider).unwrap();

        assert_eq!(result.fallback_level, 3);
        assert_eq!(result.model, HEURISTIC);
        assert_eq!(result.prompt_version, None);
        // Only doc_type, confidence and evidence at level 3 (spec §7).
        let fields = &result.fields;
        assert_eq!(fields.doc_type, DocType::P60);
        assert!(fields.confidence > 0.0 && fields.confidence <= 0.9);
        assert!(fields.evidence.is_some());
        assert_eq!(fields.person_name, None);
        assert_eq!(fields.issuer, None);
        assert_eq!(fields.issue_date, None);
        assert_eq!(fields.period_end, None);
        assert_eq!(setup.db.classification("h1").unwrap(), Some(result));

        assert_eq!(
            setup.hops(),
            [
                (0, ErrorKind::Http5xx),
                (1, ErrorKind::Network),
                (2, ErrorKind::Timeout),
                (3, ErrorKind::Ok)
            ]
        );
        let heuristic = &setup.traces()[3];
        assert_eq!(heuristic.provider, HEURISTIC);
        assert_eq!(heuristic.input_tokens, None);
        assert_eq!(heuristic.prompt_version, None);
        assert_eq!(provider.remaining(), 0);
    }

    #[test]
    fn only_one_repair_bad_json_everywhere_ends_at_the_heuristic() {
        let setup = Setup::new();
        let provider = MockProvider::new(vec![ok("nope"), ok("still no"), ok("{}")]);

        let result = setup.run(&provider).unwrap();

        assert_eq!(result.fallback_level, 3);
        assert_eq!(provider.requests().len(), 3);
        // The secondary gets the original request, not another repair.
        assert_eq!(provider.requests()[2].messages.len(), 2);
        assert_eq!(
            setup.hops(),
            [
                (0, ErrorKind::InvalidJson),
                (1, ErrorKind::InvalidJson),
                (2, ErrorKind::InvalidJson),
                (3, ErrorKind::Ok)
            ]
        );
    }

    #[test]
    fn a_cancel_never_retries_or_falls_back() {
        let setup = Setup::new();
        let provider = MockProvider::new(vec![ok(GOOD), ok(GOOD), ok(GOOD)]);

        let result = setup.run_with(&provider, &mut |_| ControlFlow::Break(()));

        assert!(matches!(result, Err(ClassifyError::Cancelled)));
        assert_eq!(provider.requests().len(), 1);
        assert_eq!(provider.remaining(), 2);
        assert_eq!(setup.hops(), [(0, ErrorKind::Cancelled)]);
        assert_eq!(setup.db.classification("h1").unwrap(), None);
    }

    #[test]
    fn a_cancel_at_the_secondary_stops_before_the_heuristic() {
        let setup = Setup::new();
        let provider = MockProvider::new(vec![
            reply("{\"doc", FinishReason::Length),
            ok("{\"stop-here\": true}"),
        ]);

        let result = setup.run_with(&provider, &mut |piece| {
            if piece.contains("stop-here") {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });

        assert!(matches!(result, Err(ClassifyError::Cancelled)));
        assert_eq!(
            setup.hops(),
            [(0, ErrorKind::Length), (2, ErrorKind::Cancelled)]
        );
        assert_eq!(setup.db.classification("h1").unwrap(), None);
    }

    #[test]
    fn a_replay_miss_fails_the_run_without_falling_back() {
        let setup = Setup::new();
        let empty = tempfile::TempDir::new().unwrap();
        let provider = ReplayProvider::new(empty.path());

        let result = setup.run_with(&provider, &mut |_| ControlFlow::Continue(()));

        let err = result.unwrap_err();
        assert!(matches!(err, ClassifyError::ReplayMiss(_)));
        // The message is fixed text; the cassette detail is only in the source.
        assert_eq!(
            err.to_string(),
            "replay has no cassette for a classify call"
        );
        // One call: no retry, no secondary, no heuristic, nothing stored.
        assert_eq!(provider.misses().len(), 1);
        assert_eq!(setup.hops(), [(0, ErrorKind::ReplayMiss)]);
        assert_eq!(setup.db.classification("h1").unwrap(), None);
    }

    #[test]
    fn a_replay_miss_at_the_repair_retry_fails_the_run() {
        // Record level 0 only: an invalid reply. The repair request at level 1 has no
        // cassette, so replay misses there.
        let cassettes = tempfile::TempDir::new().unwrap();
        let recorder = RecordingProvider::new(
            Box::new(MockProvider::new(vec![ok("not json")])),
            cassettes.path(),
        );
        let _ = Setup::new().run_with(&recorder, &mut |_| ControlFlow::Continue(()));
        assert!(recorder.take_write_errors().is_empty());

        let setup = Setup::new();
        let replay = ReplayProvider::new(cassettes.path());
        let result = setup.run_with(&replay, &mut |_| ControlFlow::Continue(()));

        assert!(matches!(result, Err(ClassifyError::ReplayMiss(_))));
        assert_eq!(
            setup.hops(),
            [(0, ErrorKind::InvalidJson), (1, ErrorKind::ReplayMiss)]
        );
        assert_eq!(replay.misses().len(), 1);
        assert_eq!(setup.db.classification("h1").unwrap(), None);
    }

    #[test]
    fn the_newest_prompt_file_is_the_one_built_in() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts/classify");
        let newest = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| {
                let name = entry.unwrap().file_name().into_string().unwrap();
                let number = name.strip_prefix('v')?.strip_suffix(".md")?;
                number.parse::<u32>().ok()
            })
            .max()
            .unwrap();
        assert_eq!(CLASSIFY_PROMPT_VERSION, format!("classify-v{newest}"));
        let text = std::fs::read_to_string(dir.join(format!("v{newest}.md"))).unwrap();
        assert_eq!(text, CLASSIFY_PROMPT);
    }

    #[test]
    fn the_prompt_defines_the_issuer_of_a_p60_and_p45_as_the_employer() {
        assert!(CLASSIFY_PROMPT.contains("`p60`, `p45`, `payslip`: the **employer**, not HMRC"));
        // Every doc type is named in the prompt, so the model knows each one.
        for doc_type in DocType::ALL {
            assert!(
                CLASSIFY_PROMPT.contains(&format!("`{}`", doc_type.as_str())),
                "{doc_type:?}"
            );
        }
    }

    #[test]
    fn the_schema_lists_every_doc_type_and_requires_every_field() {
        let schema = classification_schema().schema;
        let names: Vec<&str> = schema["properties"]["doc_type"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        let expected: Vec<&str> = DocType::ALL.iter().map(|t| t.as_str()).collect();
        assert_eq!(names, expected);
        assert_eq!(schema["additionalProperties"], json!(false));

        // The required keys are exactly the fields of the §7.3 output.
        let example = serde_json::to_value(expected_good()).unwrap();
        let mut fields: Vec<&str> = example
            .as_object()
            .unwrap()
            .keys()
            .map(|k| k.as_str())
            .collect();
        let mut required: Vec<&str> = schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        fields.sort();
        required.sort();
        assert_eq!(required, fields);
    }
}
