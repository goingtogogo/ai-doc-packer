//! The planner (spec §7.4): an agent loop in which the model picks documents for a pack
//! through four tools, and ends by calling `propose_plan`.
//!
//! - At most `MAX_TURNS` model turns. A turn may hold several tool calls; each is
//!   answered with its own `role: tool` message, in call order, by `tool_call_id`.
//! - Every turn is one `model_call` span and one trace row, inside the run's `plan` step
//!   span (spec §9).
//! - No retry and no fallback model: a failed turn ends the run. A user cancel and a
//!   replay miss end it too, with their own errors.
//!
//! The model proposes; it does not decide. The verify step re-runs every rule on the
//! plan, and `check_rules` answers come from the deterministic rules engine.

pub mod tools;

use std::collections::HashSet;
use std::ops::ControlFlow;

use chrono::NaiveDate;
use serde_json::json;

use crate::db::{DbError, IndexDb};
use crate::extract::{Page, extraction_version};
use crate::packs::Pack;
use crate::pricing::Pricing;
use crate::provider::{ErrorKind, LlmProvider, Message, ProviderError, RoleConfig, sorted_json};
use crate::rules::OwnerProfile;
use crate::telemetry::{Step, TraceContext, step_span, traced_chat};
use crate::types::DocumentFields;

use tools::{Toolbox, tool_defs};

/// The plan prompt. Built into the binary so a missing file can never change what is
/// sent; a new prompt is a new file (`v2.md`) and a new version id.
pub const PLAN_PROMPT: &str = include_str!("../../../prompts/plan/v1.md");

/// Recorded in every request, trace and cassette key built from `PLAN_PROMPT`.
pub const PLAN_PROMPT_VERSION: &str = "plan-v1";

/// The most model turns one run may take (spec §7.4). Counts turns, not tool calls.
pub const MAX_TURNS: u32 = 8;

/// One classified document the planner may offer, under a short id.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanDoc {
    /// What the model calls the document: `d1`, `d2`, ... Short, so the model copies it
    /// back without mistakes, and never a path or file name.
    pub id: String,
    /// The file's BLAKE3 hash, which maps a plan item back to its file.
    pub hash: String,
    pub fields: DocumentFields,
    /// The extracted text. Searched by `search_index`, but only `get_document` sends any
    /// of it, cut to `tools::EXCERPT_CHARS`.
    pub text: String,
}

/// One item of a proposed plan: the documents chosen for one requirement.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanItem {
    pub requirement_id: String,
    /// The ids the model gave, as in `PlanDoc::id`.
    pub doc_ids: Vec<String>,
    /// The same documents' hashes, in the same order.
    pub hashes: Vec<String>,
    /// The model's one-sentence reason, shown on the Plan card (spec §7.6).
    pub rationale: String,
}

/// The model's proposal. Not yet verified: the verify step re-runs the rules on it.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub items: Vec<PlanItem>,
    /// How many model turns it took, 1 to `MAX_TURNS`.
    pub turns: u32,
}

/// Why a run gave no plan. Messages are fixed text: the provider error, whose HTTP text
/// may quote the request, is only the `source`.
#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    /// The user stopped the run. Every turn so far is traced.
    #[error("planning cancelled by the user")]
    Cancelled,
    /// A `--replay` run had no cassette for a plan turn: the cassettes are stale.
    #[error("replay has no cassette for a plan call")]
    ReplayMiss(#[source] ProviderError),
    /// The model call failed (timeout, HTTP or network error). Not retried.
    #[error("the plan model call failed ({kind})")]
    Provider {
        kind: ErrorKind,
        #[source]
        source: ProviderError,
    },
    /// The reply was cut off at `max_tokens`, so its tool calls may be partial.
    #[error("the plan model reply was cut off at max_tokens")]
    CutOff,
    /// The model answered in plain text with no tool call, so it gave no plan.
    #[error("the plan model stopped without calling propose_plan")]
    NoPlan,
    /// `MAX_TURNS` turns went by without a valid `propose_plan`.
    #[error("the plan model did not call propose_plan within {MAX_TURNS} turns")]
    TurnLimit,
    #[error(transparent)]
    Db(#[from] DbError),
}

/// What planning needs from the app: the provider and the plan role's config.
pub struct Planner<'a> {
    pub provider: &'a dyn LlmProvider,
    /// The plan role's config (`ProviderConfig::role(ModelRole::Plan)`).
    pub role: &'a RoleConfig,
    pub pricing: &'a Pricing,
}

/// One run's inputs.
pub struct PlanInput<'a> {
    pub pack: &'a Pack,
    /// From `load_documents`.
    pub documents: &'a [PlanDoc],
    /// Every rule is judged on this date; the rules never read the clock.
    pub as_of: NaiveDate,
    /// Used by `check_rules` only; the name is never sent to the model.
    pub owner: &'a OwnerProfile,
}

impl Planner<'_> {
    /// Runs the tool loop until the model proposes a plan. Every turn's trace row is
    /// stored in `db`, including a failed or cancelled one. `trace` should be a `Plan`
    /// step. `on_token` is the stop button: returning `Break` cancels the run.
    pub fn plan(
        &self,
        db: &IndexDb,
        input: &PlanInput,
        trace: &TraceContext,
        on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<Plan, PlanError> {
        // Another step's context would store every turn's trace row under that step.
        debug_assert_eq!(
            trace.step(),
            Step::Plan,
            "the planner needs a Plan trace step"
        );
        let span = step_span(trace);
        let _entered = span.enter();

        let toolbox = Toolbox {
            pack: input.pack,
            documents: input.documents,
            as_of: input.as_of,
            owner: input.owner,
        };
        let scope = cassette_scope(input.owner, input.pack, input.as_of);
        let mut messages = vec![
            Message::system(PLAN_PROMPT),
            Message::user(task_message(input.pack, input.as_of)),
        ];

        for turn in 1..=MAX_TURNS {
            let mut request = self.role.request(messages.clone());
            request.tools = tool_defs();
            request.prompt_version = Some(PLAN_PROMPT_VERSION.to_string());
            request.cassette_scope = Some(scope.clone());

            let (outcome, record) =
                traced_chat(self.provider, &request, on_token, trace, self.pricing);
            // Stored first, so a failed or cancelled turn is traced too.
            db.insert_trace(&record)?;

            let response = match outcome {
                Ok(response) => response,
                Err(ProviderError::Cancelled { .. }) => return Err(PlanError::Cancelled),
                Err(error @ ProviderError::ReplayMiss { .. }) => {
                    return Err(PlanError::ReplayMiss(error));
                }
                Err(source) => {
                    return Err(PlanError::Provider {
                        kind: record.error_kind,
                        source,
                    });
                }
            };
            if record.error_kind == ErrorKind::Length {
                return Err(PlanError::CutOff);
            }
            if response.tool_calls.is_empty() {
                return Err(PlanError::NoPlan);
            }

            // The assistant turn goes first, then one answer per call in call order:
            // the API rejects a tool message whose call it has not seen.
            messages.push(Message::assistant(
                response.content,
                response.tool_calls.clone(),
            ));
            let mut plan = None;
            let answers = toolbox.run_turn(&response.tool_calls);
            for (call, answer) in response.tool_calls.iter().zip(answers) {
                messages.push(Message::tool_result(call.id.clone(), answer.text));
                // The first valid proposal wins. The turn's other calls are still
                // answered, so the conversation stays complete.
                if plan.is_none() {
                    plan = answer.plan;
                }
            }
            if let Some(items) = plan {
                tracing::info!(turns = turn, "plan proposed");
                return Ok(Plan { items, turns: turn });
            }
        }
        Err(PlanError::TurnLimit)
    }
}

/// What a planner cassette scope is hashed from. A struct, not a `json!` map: its fields
/// always serialize in this order, whatever serde_json features the build turns on.
#[derive(serde::Serialize)]
struct ScopeInput<'a> {
    owner_name: &'a str,
    owner_aliases: &'a [String],
    pack_id: &'a str,
    as_of: NaiveDate,
}

/// Keeps one run's cassettes apart from another's. The owner name is never sent, so two
/// owners of the same pack send an identical first turn; without a scope the second
/// recording would be skipped as "already there" and replay would hand them the first
/// owner's reply. Hashed, so no name ever lands in a cassette file. Built from JSON, not by
/// gluing strings, so ("ab", "c") and ("a", "bc") can't collide.
fn cassette_scope(owner: &OwnerProfile, pack: &Pack, as_of: NaiveDate) -> String {
    let input = ScopeInput {
        owner_name: &owner.name,
        owner_aliases: &owner.aliases,
        pack_id: &pack.id,
        as_of,
    };
    // Strings and a date always serialize; the empty fallback can't happen.
    let json = serde_json::to_string(&input).unwrap_or_default();
    blake3::hash(json.as_bytes()).to_hex().to_string()
}

/// The first user message: the pack's requirements and the as-of date. Ids, labels, types
/// and rule names only. The owner profile (name and aliases) is never sent: the rules
/// engine checks names. Documents' own `person_name` fields do reach the model, through
/// the tool answers.
fn task_message(pack: &Pack, as_of: NaiveDate) -> String {
    let requirements: Vec<_> = pack
        .requirements
        .iter()
        .map(|req| {
            json!({
                "id": req.id,
                "label": req.label,
                "doc_types": req.doc_types,
                "count": req.count,
                "optional": req.optional,
                "rules": req.rules.iter().map(|rule| rule.name()).collect::<Vec<_>>(),
            })
        })
        .collect();
    let task = json!({
        "pack": pack.name,
        "as_of": as_of,
        "requirements": requirements,
    });
    // Sorted, so this text (part of the cassette key) is the same in every build: see
    // `sorted_json`.
    let task = sorted_json(&task);
    format!("Build this pack. Call propose_plan when done.\n\n{task:#}")
}

/// Every classified file of the latest index run, one per file content (a second copy
/// with the same hash is the same document), in path order so ids are the same each run
/// over the same index. Files with no classification are left out: there is nothing to
/// plan with. Text comes from the extraction cache; a file with none has empty text.
pub fn load_documents(db: &IndexDb) -> Result<Vec<PlanDoc>, DbError> {
    let mut files = db.current_files()?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let version = extraction_version();

    let mut documents = Vec::new();
    let mut seen_hashes = HashSet::new();
    for file in files {
        if !seen_hashes.insert(file.hash.clone()) {
            continue;
        }
        let Some(classification) = db.classification(&file.hash)? else {
            continue;
        };
        let pages = db.extraction(&file.hash, &version)?.unwrap_or_default();
        documents.push(PlanDoc {
            id: format!("d{}", documents.len() + 1),
            hash: file.hash,
            fields: classification.fields,
            text: page_text(&pages),
        });
    }
    Ok(documents)
}

/// The text of every page that has some, in page order, with a blank line between.
fn page_text(pages: &[Page]) -> String {
    let texts: Vec<&str> = pages
        .iter()
        .filter_map(|page| match page {
            Page::Text(text) => Some(text.as_str()),
            Page::Transcribed { text, .. } => Some(text.as_str()),
            Page::NoTextLayer => None,
        })
        .collect();
    texts.join("\n\n")
}

/// Documents, a pack and scripted turns shared by the planner and tool tests.
#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;
    use crate::packs::parse_pack;
    use crate::provider::{ChatResponse, FinishReason, MockStep, ToolCall, Usage};
    use crate::types::DocType;

    pub const PACK_YAML: &str = "
id: test
name: Test pack
requirements:
  - id: passport
    label: Passport
    doc_types: [passport]
    count: 1
    rules: [not_expired, name_matches_owner]
  - id: payslips
    label: Payslips, last 3 months
    doc_types: [payslip]
    count: 3
    rules: [{ covers_last_months: 3 }]
";

    pub fn pack() -> Pack {
        parse_pack(PACK_YAML).unwrap()
    }

    pub fn owner() -> OwnerProfile {
        OwnerProfile {
            name: "Alex Example".into(),
            aliases: Vec::new(),
        }
    }

    pub fn as_of() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 4, 10).unwrap()
    }

    pub fn date(text: &str) -> Option<NaiveDate> {
        Some(NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap())
    }

    pub fn fields(doc_type: DocType) -> DocumentFields {
        DocumentFields {
            doc_type,
            confidence: 0.9,
            person_name: Some("Alex Example".into()),
            issue_date: None,
            expiry_date: None,
            period_start: None,
            period_end: None,
            issuer: None,
            evidence: Some("classifier quote".into()),
        }
    }

    /// d1 a passport, d2 to d4 three payslips (January to March 2026).
    pub fn documents() -> Vec<PlanDoc> {
        let mut passport = fields(DocType::Passport);
        passport.expiry_date = date("2030-01-01");
        passport.issuer = Some("HM Passport Office".into());
        let mut docs = vec![PlanDoc {
            id: "d1".into(),
            hash: "hash-passport".into(),
            fields: passport,
            text: "PASSPORT text of d1".into(),
        }];
        for (n, month) in ["01", "02", "03"].iter().enumerate() {
            let mut payslip = fields(DocType::Payslip);
            payslip.period_start = date(&format!("2026-{month}-01"));
            payslip.period_end = date(&format!("2026-{month}-28"));
            payslip.issuer = Some("Example Ltd".into());
            docs.push(PlanDoc {
                id: format!("d{}", n + 2),
                hash: format!("hash-payslip-{month}"),
                fields: payslip,
                text: format!("Payslip for month {month}"),
            });
        }
        docs
    }

    pub fn call(id: &str, name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
        }
    }

    /// One model turn: some text (the mock streams it, so a cancel can land) and calls.
    pub fn turn(content: &str, calls: Vec<ToolCall>) -> MockStep {
        let finish_reason = if calls.is_empty() {
            FinishReason::Stop
        } else {
            FinishReason::ToolCalls
        };
        MockStep::Reply(ChatResponse {
            content: content.into(),
            tool_calls: calls,
            usage: Usage {
                input_tokens: 200,
                output_tokens: 40,
                estimated: false,
            },
            finish_reason,
            latency_ms: 15,
            ttft_ms: Some(3),
        })
    }

    pub const GOOD_PLAN: &str = r#"{"items": [
        {"requirement_id": "passport", "doc_ids": ["d1"], "rationale": "Valid passport."},
        {"requirement_id": "payslips", "doc_ids": ["d2", "d3", "d4"], "rationale": "Last three months."}
    ]}"#;
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;
    use crate::classify::Classification;
    use crate::provider::{
        ChatRequest, ContentPart, FinishReason, MockProvider, MockStep, ModelRole, ReplayProvider,
        Role,
    };
    use crate::telemetry::TraceRecord;
    use crate::types::DocType;

    struct Setup {
        db: IndexDb,
        role: RoleConfig,
        pricing: Pricing,
        pack: Pack,
        documents: Vec<PlanDoc>,
        owner: OwnerProfile,
        trace: TraceContext,
    }

    impl Setup {
        fn new() -> Setup {
            Setup {
                db: IndexDb::open_in_memory().unwrap(),
                role: RoleConfig::default_for(ModelRole::Plan),
                pricing: Pricing::bundled().unwrap(),
                pack: pack(),
                documents: documents(),
                owner: owner(),
                trace: TraceContext::new_run(Step::Plan),
            }
        }

        fn run_with(
            &self,
            provider: &dyn LlmProvider,
            on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
        ) -> Result<Plan, PlanError> {
            let planner = Planner {
                provider,
                role: &self.role,
                pricing: &self.pricing,
            };
            let input = PlanInput {
                pack: &self.pack,
                documents: &self.documents,
                as_of: as_of(),
                owner: &self.owner,
            };
            planner.plan(&self.db, &input, &self.trace, on_token)
        }

        fn run(&self, provider: &MockProvider) -> Result<Plan, PlanError> {
            self.run_with(provider, &mut |_| ControlFlow::Continue(()))
        }

        fn traces(&self) -> Vec<TraceRecord> {
            self.db.traces().unwrap().traces
        }

        fn kinds(&self) -> Vec<ErrorKind> {
            self.traces().iter().map(|t| t.error_kind).collect()
        }
    }

    fn text_of(message: &Message) -> String {
        match &message.content[..] {
            [ContentPart::Text { text }] => text.clone(),
            other => panic!("expected one text part, got {other:?}"),
        }
    }

    /// The `role: tool` messages at the end of a request, as (call id, answer JSON).
    fn tool_answers(request: &ChatRequest) -> Vec<(String, serde_json::Value)> {
        request
            .messages
            .iter()
            .rev()
            .take_while(|m| m.role == Role::Tool)
            .map(|m| {
                let answer = serde_json::from_str(&text_of(m)).unwrap();
                (m.tool_call_id.clone().unwrap(), answer)
            })
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }

    fn search(id: &str, types: &str) -> crate::provider::ToolCall {
        call(
            id,
            tools::SEARCH_INDEX,
            &format!(r#"{{"doc_types": [{types}]}}"#),
        )
    }

    fn propose(id: &str, plan: &str) -> crate::provider::ToolCall {
        call(id, tools::PROPOSE_PLAN, plan)
    }

    #[test]
    fn parallel_calls_are_each_answered_by_id_and_the_plan_ends_the_loop() {
        let setup = Setup::new();
        let provider = MockProvider::new(vec![
            turn(
                "Searching.",
                vec![
                    search("call_a", r#""passport""#),
                    search("call_b", r#""payslip""#),
                ],
            ),
            turn("", vec![propose("call_c", GOOD_PLAN)]),
            turn("never sent", Vec::new()),
        ]);

        let plan = setup.run(&provider).unwrap();

        assert_eq!(plan.turns, 2);
        assert_eq!(plan.items.len(), 2);
        assert_eq!(plan.items[0].requirement_id, "passport");
        assert_eq!(plan.items[0].hashes, ["hash-passport"]);
        assert_eq!(plan.items[1].doc_ids, ["d2", "d3", "d4"]);
        assert_eq!(
            plan.items[1].hashes,
            ["hash-payslip-01", "hash-payslip-02", "hash-payslip-03"]
        );
        assert_eq!(plan.items[1].rationale, "Last three months.");
        assert_eq!(provider.remaining(), 1);

        let requests = provider.requests();
        assert_eq!(requests.len(), 2);
        // The second request: the assistant turn with both calls, then one answer each,
        // in call order.
        let sent = &requests[1].messages;
        let assistant = &sent[sent.len() - 3];
        assert_eq!(assistant.role, Role::Assistant);
        assert_eq!(assistant.tool_calls.len(), 2);
        let answers = tool_answers(&requests[1]);
        let ids: Vec<&str> = answers.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["call_a", "call_b"]);
        assert_eq!(answers[0].1["documents"][0]["id"], "d1");
        assert_eq!(answers[1].1["documents"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn every_request_carries_the_prompt_file_the_tools_and_the_plan_role() {
        let mut setup = Setup::new();
        // The owner profile is never sent. Documents' own person_name fields are, so the
        // check uses an alias that is on no document: finding it would mean the profile
        // was sent.
        setup.owner.aliases = vec!["Owner Alias Only".into()];
        let provider = MockProvider::new(vec![
            turn("", vec![search("call_a", r#""passport""#)]),
            turn("", vec![propose("call_b", GOOD_PLAN)]),
        ]);

        setup.run(&provider).unwrap();

        for request in provider.requests() {
            assert_eq!(request.prompt_version.as_deref(), Some("plan-v1"));
            assert_eq!(request.model, setup.role.model);
            assert_eq!(request.max_tokens, Some(setup.role.max_tokens));
            let names: Vec<&str> = request.tools.iter().map(|t| t.name.as_str()).collect();
            assert_eq!(
                names,
                [
                    "search_index",
                    "get_document",
                    "check_rules",
                    "propose_plan"
                ]
            );
            assert_eq!(request.messages[0].role, Role::System);
            assert_eq!(text_of(&request.messages[0]), PLAN_PROMPT);
            // The task names the requirements and the as-of date, never the owner profile.
            let task = text_of(&request.messages[1]);
            assert!(task.contains("\"payslips\""), "{task}");
            assert!(task.contains("covers_last_months"), "{task}");
            assert!(task.contains("2026-04-10"), "{task}");
            assert!(!format!("{request:?}").contains("Owner Alias Only"));
        }
    }

    #[test]
    fn the_cassette_scope_changes_with_owner_aliases_pack_and_date_only() {
        let base = cassette_scope(&owner(), &pack(), as_of());
        assert_eq!(base, cassette_scope(&owner(), &pack(), as_of()));
        // A hash, so the name never lands in a cassette file.
        assert_eq!(base.len(), 64);
        assert!(!base.contains("Alex"));

        let mut renamed = owner();
        renamed.name = "Sam Sample".into();
        let mut aliased = owner();
        aliased.aliases = vec!["A. Example".into()];
        let mut other_pack = pack();
        other_pack.id = "other".into();
        let later = as_of().succ_opt().unwrap();
        for changed in [
            cassette_scope(&renamed, &pack(), as_of()),
            cassette_scope(&aliased, &pack(), as_of()),
            cassette_scope(&owner(), &other_pack, as_of()),
            cassette_scope(&owner(), &pack(), later),
        ] {
            assert_ne!(changed, base);
        }
    }

    #[test]
    fn two_owners_with_one_first_request_record_and_replay_their_own_runs() {
        use crate::provider::{CassetteKey, RecordingProvider};

        // The owner name is never sent, so both owners' first turn is the same request.
        // Each owner's model run goes its own way from there.
        let alex = Setup::new();
        let mut sam = Setup::new();
        sam.owner.name = "Sam Sample".into();
        let sam_plan = GOOD_PLAN.replace("Valid passport.", "Sam's passport.");
        let alex_script = vec![
            turn("", vec![search("call_a", r#""passport""#)]),
            turn("", vec![propose("call_b", GOOD_PLAN)]),
        ];
        let sam_script = vec![turn("", vec![propose("call_c", &sam_plan)])];

        let dir = tempfile::TempDir::new().unwrap();
        let alex_recorder =
            RecordingProvider::new(Box::new(MockProvider::new(alex_script)), dir.path());
        let alex_live = alex.run_with(&alex_recorder, &mut |_| ControlFlow::Continue(()));
        let sam_recorder =
            RecordingProvider::new(Box::new(MockProvider::new(sam_script)), dir.path());
        let sam_live = sam.run_with(&sam_recorder, &mut |_| ControlFlow::Continue(()));
        let (alex_live, sam_live) = (alex_live.unwrap(), sam_live.unwrap());
        assert_eq!(sam_live.items[0].rationale, "Sam's passport.");
        // Before scopes, Sam's first reply was skipped as "already there".
        assert_eq!(alex_recorder.skipped(), 0);
        assert_eq!(sam_recorder.skipped(), 0);

        // Two of the three cassettes share an input hash and differ only by scope: the
        // requests really were the same, and the scope alone keeps them apart.
        let keys: Vec<CassetteKey> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| {
                let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
                serde_json::from_str(&text).unwrap()
            })
            .collect();
        assert_eq!(keys.len(), 3);
        let shared: Vec<&CassetteKey> = keys
            .iter()
            .filter(|key| {
                keys.iter()
                    .filter(|k| k.input_hash == key.input_hash)
                    .count()
                    == 2
            })
            .collect();
        assert_eq!(shared.len(), 2);
        assert_ne!(shared[0].scope, shared[1].scope);

        for (setup, live) in [(&alex, &alex_live), (&sam, &sam_live)] {
            let replay = ReplayProvider::new(dir.path());
            let replayed = setup
                .run_with(&replay, &mut |_| ControlFlow::Continue(()))
                .unwrap();
            assert_eq!(&replayed, live);
            assert!(replay.misses().is_empty());
        }
    }

    #[test]
    fn each_turn_is_a_trace_row_under_the_plan_step() {
        let setup = Setup::new();
        let provider = MockProvider::new(vec![
            turn("", vec![search("call_a", r#""passport""#)]),
            turn("", vec![propose("call_b", GOOD_PLAN)]),
        ]);

        setup.run(&provider).unwrap();

        let traces = setup.traces();
        assert_eq!(traces.len(), 2);
        for trace in &traces {
            assert_eq!(trace.step, Step::Plan);
            assert_eq!(trace.request_id(), setup.trace.request_id());
            assert_eq!(trace.parent_id(), Some(setup.trace.step_id()));
            assert_eq!(trace.prompt_version.as_deref(), Some("plan-v1"));
            assert_eq!(trace.error_kind, ErrorKind::Ok);
            assert_eq!(trace.input_tokens, Some(200));
        }
        assert_ne!(traces[0].call_id(), traces[1].call_id());
    }

    #[test]
    fn the_loop_stops_after_8_turns_without_a_plan() {
        let setup = Setup::new();
        let script: Vec<MockStep> = (0..9)
            .map(|n| turn("", vec![search(&format!("call_{n}"), r#""passport""#)]))
            .collect();
        let provider = MockProvider::new(script);

        let result = setup.run(&provider);

        assert!(matches!(result, Err(PlanError::TurnLimit)), "{result:?}");
        assert_eq!(provider.requests().len(), 8);
        assert_eq!(provider.remaining(), 1);
        assert_eq!(setup.traces().len(), 8);
    }

    #[test]
    fn a_plan_on_the_8th_turn_is_accepted() {
        let setup = Setup::new();
        let mut script: Vec<MockStep> = (0..7)
            .map(|n| turn("", vec![search(&format!("call_{n}"), r#""passport""#)]))
            .collect();
        script.push(turn("", vec![propose("call_last", GOOD_PLAN)]));
        let provider = MockProvider::new(script);

        let plan = setup.run(&provider).unwrap();

        assert_eq!(plan.turns, MAX_TURNS);
    }

    #[test]
    fn an_unknown_tool_gets_an_error_answer_and_the_loop_goes_on() {
        let setup = Setup::new();
        let provider = MockProvider::new(vec![
            turn("", vec![call("call_x", "delete_files", "{}")]),
            turn("", vec![propose("call_y", GOOD_PLAN)]),
        ]);

        let plan = setup.run(&provider).unwrap();

        assert_eq!(plan.turns, 2);
        let answers = tool_answers(&provider.requests()[1]);
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0].0, "call_x");
        let error = answers[0].1["error"].as_str().unwrap();
        assert!(error.contains("unknown tool `delete_files`"), "{error}");
    }

    #[test]
    fn bad_tool_arguments_get_error_answers_and_the_loop_goes_on() {
        let setup = Setup::new();
        let provider = MockProvider::new(vec![
            turn(
                "",
                vec![
                    // Not JSON at all.
                    call("call_1", tools::GET_DOCUMENT, r#"{"id": "d1""#),
                    // JSON of the wrong shape.
                    call("call_2", tools::CHECK_RULES, r#"{"doc_id": 7}"#),
                    // A type that does not exist.
                    call(
                        "call_3",
                        tools::SEARCH_INDEX,
                        r#"{"doc_types": ["mortgage"]}"#,
                    ),
                    // A plan with no items list.
                    call("call_4", tools::PROPOSE_PLAN, r#"{"plan": []}"#),
                ],
            ),
            turn("", vec![propose("call_5", GOOD_PLAN)]),
        ]);

        let plan = setup.run(&provider).unwrap();

        assert_eq!(plan.turns, 2);
        let answers = tool_answers(&provider.requests()[1]);
        let ids: Vec<&str> = answers.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["call_1", "call_2", "call_3", "call_4"]);
        for (id, answer) in &answers {
            let error = answer["error"].as_str().unwrap_or_default();
            assert!(error.starts_with("bad arguments:"), "{id}: {answer}");
        }
    }

    #[test]
    fn a_plan_with_an_unknown_id_is_refused_and_the_model_may_try_again() {
        let setup = Setup::new();
        let bad = GOOD_PLAN.replace("\"d4\"", "\"d99\"");
        let unknown_req = GOOD_PLAN.replace("\"passport\", \"doc_ids\"", "\"visa\", \"doc_ids\"");
        assert_ne!(unknown_req, GOOD_PLAN);
        let provider = MockProvider::new(vec![
            turn("", vec![propose("call_1", &bad)]),
            turn("", vec![propose("call_2", &unknown_req)]),
            turn("", vec![propose("call_3", GOOD_PLAN)]),
        ]);

        let plan = setup.run(&provider).unwrap();

        assert_eq!(plan.turns, 3);
        let requests = provider.requests();
        let first = &tool_answers(&requests[1])[0].1;
        assert!(
            first["error"].as_str().unwrap().contains("`d99`"),
            "{first}"
        );
        let second = &tool_answers(&requests[2])[0].1;
        assert!(
            second["error"].as_str().unwrap().contains("`visa`"),
            "{second}"
        );
    }

    #[test]
    fn a_plan_that_leaves_out_a_required_slot_is_refused_and_retried() {
        let setup = Setup::new();
        let passport_only =
            r#"{"items": [{"requirement_id": "passport", "doc_ids": ["d1"], "rationale": "a"}]}"#;
        let provider = MockProvider::new(vec![
            turn("", vec![propose("call_1", passport_only)]),
            turn("", vec![propose("call_2", GOOD_PLAN)]),
        ]);

        let plan = setup.run(&provider).unwrap();

        assert_eq!(plan.turns, 2);
        assert_eq!(plan.items.len(), 2);
        let refused = &tool_answers(&provider.requests()[1])[0];
        assert_eq!(refused.0, "call_1");
        let error = refused.1["error"].as_str().unwrap();
        assert!(error.contains("payslips"), "{error}");
    }

    #[test]
    fn a_plan_next_to_other_calls_ends_the_loop_after_this_turn() {
        let setup = Setup::new();
        let provider = MockProvider::new(vec![
            turn(
                "",
                vec![
                    search("call_a", r#""payslip""#),
                    propose("call_b", GOOD_PLAN),
                    call(
                        "call_c",
                        tools::CHECK_RULES,
                        r#"{"doc_id": "d1", "requirement_id": "passport"}"#,
                    ),
                ],
            ),
            turn("never sent", Vec::new()),
        ]);

        let plan = setup.run(&provider).unwrap();

        assert_eq!(plan.turns, 1);
        assert_eq!(plan.items.len(), 2);
        assert_eq!(provider.requests().len(), 1);
    }

    #[test]
    fn a_text_reply_with_no_tool_call_is_no_plan() {
        let setup = Setup::new();
        let provider = MockProvider::new(vec![
            turn(
                "Here is your pack: the passport and three payslips.",
                Vec::new(),
            ),
            turn("", vec![propose("call_a", GOOD_PLAN)]),
        ]);

        let result = setup.run(&provider);

        assert!(matches!(result, Err(PlanError::NoPlan)), "{result:?}");
        assert_eq!(provider.requests().len(), 1);
        assert_eq!(setup.kinds(), [ErrorKind::Ok]);
    }

    #[test]
    fn a_cancel_stops_the_loop_with_no_retry() {
        let setup = Setup::new();
        let provider = MockProvider::new(vec![
            turn("Searching first.", vec![search("call_a", r#""passport""#)]),
            turn("stop-here now", vec![search("call_b", r#""payslip""#)]),
            turn("", vec![propose("call_c", GOOD_PLAN)]),
        ]);

        let result = setup.run_with(&provider, &mut |piece| {
            if piece.contains("stop-here") {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });

        assert!(matches!(result, Err(PlanError::Cancelled)), "{result:?}");
        assert_eq!(provider.requests().len(), 2);
        assert_eq!(provider.remaining(), 1);
        assert_eq!(setup.kinds(), [ErrorKind::Ok, ErrorKind::Cancelled]);
    }

    #[test]
    fn a_replay_miss_fails_the_run_without_falling_back() {
        let setup = Setup::new();
        let empty = tempfile::TempDir::new().unwrap();
        let provider = ReplayProvider::new(empty.path());

        let result = setup.run_with(&provider, &mut |_| ControlFlow::Continue(()));

        let err = result.unwrap_err();
        assert!(matches!(err, PlanError::ReplayMiss(_)), "{err:?}");
        assert_eq!(err.to_string(), "replay has no cassette for a plan call");
        assert_eq!(provider.misses().len(), 1);
        assert_eq!(setup.kinds(), [ErrorKind::ReplayMiss]);
    }

    #[test]
    fn a_provider_error_ends_the_run_with_no_retry_and_no_server_text() {
        let setup = Setup::new();
        let provider = MockProvider::new(vec![
            MockStep::Http {
                status: 503,
                message: "server text quoting the request".into(),
            },
            turn("", vec![propose("call_a", GOOD_PLAN)]),
        ]);

        let err = setup.run(&provider).unwrap_err();

        assert!(
            matches!(
                err,
                PlanError::Provider {
                    kind: ErrorKind::Http5xx,
                    ..
                }
            ),
            "{err:?}"
        );
        assert_eq!(err.to_string(), "the plan model call failed (http_5xx)");
        assert_eq!(provider.requests().len(), 1);
        assert_eq!(setup.kinds(), [ErrorKind::Http5xx]);
    }

    #[test]
    fn a_cut_off_reply_ends_the_run() {
        let setup = Setup::new();
        let MockStep::Reply(mut response) = turn("", vec![propose("call_a", GOOD_PLAN)]) else {
            unreachable!()
        };
        response.finish_reason = FinishReason::Length;
        let provider = MockProvider::new(vec![MockStep::Reply(response)]);

        let result = setup.run(&provider);

        assert!(matches!(result, Err(PlanError::CutOff)), "{result:?}");
        assert_eq!(setup.kinds(), [ErrorKind::Length]);
    }

    #[test]
    fn no_prompt_holds_more_document_text_than_the_excerpt_limit() {
        let mut setup = Setup::new();
        // A long text in a script with multi-byte letters, with a marker past the limit.
        let long = format!("Début {} SECRET_TAIL", "é".repeat(tools::EXCERPT_CHARS * 2));
        setup.documents[0].text = long.clone();
        let provider = MockProvider::new(vec![
            turn(
                "",
                vec![
                    call("call_a", tools::SEARCH_INDEX, r#"{"text": "secret_tail"}"#),
                    call("call_b", tools::GET_DOCUMENT, r#"{"id": "d1"}"#),
                ],
            ),
            turn("", vec![propose("call_c", GOOD_PLAN)]),
        ]);

        setup.run(&provider).unwrap();

        let requests = provider.requests();
        let answers = tool_answers(&requests[1]);
        // The search finds the document by its text but sends none of it.
        assert_eq!(answers[0].1["documents"][0]["id"], "d1");
        assert!(!answers[0].1.to_string().contains("Début"));
        let excerpt = answers[1].1["excerpt"].as_str().unwrap();
        assert_eq!(excerpt.chars().count(), tools::EXCERPT_CHARS);
        assert!(long.starts_with(excerpt));
        assert_eq!(answers[1].1["excerpt_truncated"], true);
        for request in &requests {
            assert!(!format!("{request:?}").contains("SECRET_TAIL"));
        }
    }

    #[test]
    fn the_newest_prompt_file_is_the_one_built_in() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts/plan");
        let newest = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| {
                let name = entry.unwrap().file_name().into_string().unwrap();
                let number = name.strip_prefix('v')?.strip_suffix(".md")?;
                number.parse::<u32>().ok()
            })
            .max()
            .unwrap();
        assert_eq!(PLAN_PROMPT_VERSION, format!("plan-v{newest}"));
        let text = std::fs::read_to_string(dir.join(format!("v{newest}.md"))).unwrap();
        assert_eq!(text, PLAN_PROMPT);
        // The prompt names every tool, so the model knows each one.
        for tool in tools::tool_defs() {
            assert!(
                PLAN_PROMPT.contains(&format!("`{}`", tool.name)),
                "{}",
                tool.name
            );
        }
    }

    fn classification(doc_type: DocType) -> Classification {
        Classification {
            fields: fields(doc_type),
            fallback_level: 0,
            model: "test-model".into(),
            prompt_version: Some("classify-v1".into()),
        }
    }

    #[test]
    fn documents_load_in_path_order_one_per_hash_classified_only() {
        let dir = tempfile::tempdir().unwrap();
        // b and c hold the same bytes: one document. d is never classified.
        std::fs::write(dir.path().join("a.pdf"), "passport bytes").unwrap();
        std::fs::write(dir.path().join("b.pdf"), "payslip bytes").unwrap();
        std::fs::write(dir.path().join("c.pdf"), "payslip bytes").unwrap();
        std::fs::write(dir.path().join("d.pdf"), "unclassified bytes").unwrap();
        let mut db = IndexDb::open_in_memory().unwrap();
        db.reindex(&[dir.path()]).unwrap();
        let mut files = db.current_files().unwrap();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let (a, b) = (files[0].hash.clone(), files[1].hash.clone());
        db.store_classification(&a, &classification(DocType::Passport))
            .unwrap();
        db.store_classification(&b, &classification(DocType::Payslip))
            .unwrap();
        db.store_extraction(
            &a,
            &extraction_version(),
            &[
                Page::Text("page one".into()),
                Page::NoTextLayer,
                Page::Text("page three".into()),
            ],
        )
        .unwrap();
        // An extraction by an older version is not read.
        db.store_extraction(&b, "old-version", &[Page::Text("stale".into())])
            .unwrap();

        let documents = load_documents(&db).unwrap();

        assert_eq!(documents.len(), 2);
        assert_eq!(documents[0].id, "d1");
        assert_eq!(documents[0].hash, a);
        assert_eq!(documents[0].fields.doc_type, DocType::Passport);
        assert_eq!(documents[0].text, "page one\n\npage three");
        assert_eq!(documents[1].id, "d2");
        assert_eq!(documents[1].hash, b);
        assert_eq!(documents[1].text, "");
    }
}
