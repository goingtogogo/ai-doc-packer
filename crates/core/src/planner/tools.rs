//! The planner's four tools (spec §7.4): their definitions for the model, and running
//! one call against the loaded documents and the pack.
//!
//! Every answer is JSON text for a `role: tool` message. A call the planner cannot run
//! (an unknown tool, bad arguments, an unknown id) gets `{"error": "..."}` back, so the
//! model can correct itself on its next turn instead of the run failing.
//!
//! What goes into a prompt: ids and classified fields, rule results, and at most
//! `EXCERPT_CHARS` characters of one document's text from `get_document`. No other tool
//! returns document text, and no tool returns a path or file name.

use std::collections::HashSet;

use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::packs::{Pack, Requirement};
use crate::provider::{ToolCall, ToolDef, sorted_json};
use crate::rules::set::{Candidate, check_requirement};
use crate::rules::{OwnerProfile, RuleResult};
use crate::types::DocType;

use super::{PlanDoc, PlanItem};

pub const SEARCH_INDEX: &str = "search_index";
pub const GET_DOCUMENT: &str = "get_document";
pub const CHECK_RULES: &str = "check_rules";
pub const PROPOSE_PLAN: &str = "propose_plan";

/// The most characters of a document's text `get_document` returns. Enough for a title,
/// names and dates; a full bank statement would cost tokens and send more of the user's
/// text than the plan needs.
pub const EXCERPT_CHARS: usize = 1500;

/// The most characters of the classifier's `evidence` that `get_document` returns. The
/// evidence is the model's quote from the document, so it is cut like the excerpt; a
/// sentence is all it should ever be.
pub const EVIDENCE_CHARS: usize = 200;

/// The most documents one `search_index` answer lists, so one broad search cannot fill
/// the prompt. The answer says how many more matched.
pub const MAX_SEARCH_RESULTS: usize = 50;

/// The most `get_document` calls answered in one turn. Each answer carries up to
/// `EXCERPT_CHARS` of text, so this caps how much document text one turn can add to the
/// prompt. Further calls in the turn get an error answer and may be asked again next turn.
pub const MAX_GET_DOCUMENT_PER_TURN: usize = 10;

/// What the planner needs to answer tool calls. Borrowed for one run.
pub(crate) struct Toolbox<'a> {
    pub pack: &'a Pack,
    pub documents: &'a [PlanDoc],
    pub as_of: NaiveDate,
    pub owner: &'a OwnerProfile,
}

/// The answer to one tool call: the text for its `role: tool` message, and the plan
/// when the call was a valid `propose_plan`.
pub(crate) struct ToolAnswer {
    pub text: String,
    pub plan: Option<Vec<PlanItem>>,
}

impl ToolAnswer {
    fn result(value: Value) -> ToolAnswer {
        ToolAnswer {
            // Sorted, so the text (part of the next request's cassette key) is the same in
            // every build: see `sorted_json`.
            text: sorted_json(&value).to_string(),
            plan: None,
        }
    }

    fn error(message: impl Into<String>) -> ToolAnswer {
        ToolAnswer::result(json!({ "error": message.into() }))
    }
}

impl Toolbox<'_> {
    /// Answers every call of one model turn, in call order, one answer per call.
    pub fn run_turn(&self, calls: &[ToolCall]) -> Vec<ToolAnswer> {
        let mut documents_read = 0;
        calls
            .iter()
            .map(|call| {
                if call.name == GET_DOCUMENT {
                    documents_read += 1;
                    if documents_read > MAX_GET_DOCUMENT_PER_TURN {
                        return ToolAnswer::error(format!(
                            "at most {MAX_GET_DOCUMENT_PER_TURN} get_document calls are \
                             answered per turn; ask for this one again next turn"
                        ));
                    }
                }
                self.run(call)
            })
            .collect()
    }

    /// Runs one tool call. Never fails: every problem becomes an error answer.
    pub fn run(&self, call: &ToolCall) -> ToolAnswer {
        match call.name.as_str() {
            SEARCH_INDEX => match parse::<SearchArgs>(&call.arguments) {
                Ok(args) => self.search_index(&args),
                Err(answer) => answer,
            },
            GET_DOCUMENT => match parse::<GetDocumentArgs>(&call.arguments) {
                Ok(args) => self.get_document(&args),
                Err(answer) => answer,
            },
            CHECK_RULES => match parse::<CheckRulesArgs>(&call.arguments) {
                Ok(args) => self.check_rules(&args),
                Err(answer) => answer,
            },
            PROPOSE_PLAN => match parse::<ProposePlanArgs>(&call.arguments) {
                Ok(args) => self.propose_plan(args),
                Err(answer) => answer,
            },
            other => ToolAnswer::error(format!(
                "unknown tool `{other}`; the tools are {SEARCH_INDEX}, {GET_DOCUMENT}, \
                 {CHECK_RULES} and {PROPOSE_PLAN}"
            )),
        }
    }

    fn document(&self, id: &str) -> Option<&PlanDoc> {
        self.documents.iter().find(|doc| doc.id == id)
    }

    fn requirement(&self, id: &str) -> Option<&Requirement> {
        self.pack.requirements.iter().find(|req| req.id == id)
    }

    fn search_index(&self, args: &SearchArgs) -> ToolAnswer {
        let matches: Vec<&PlanDoc> = self
            .documents
            .iter()
            .filter(|doc| args.matches(doc))
            .collect();
        let listed: Vec<Value> = matches
            .iter()
            .take(MAX_SEARCH_RESULTS)
            .map(|doc| summary(doc))
            .collect();
        let more = matches.len().saturating_sub(MAX_SEARCH_RESULTS);
        ToolAnswer::result(json!({ "documents": listed, "more": more }))
    }

    fn get_document(&self, args: &GetDocumentArgs) -> ToolAnswer {
        let Some(doc) = self.document(&args.id) else {
            return ToolAnswer::error(unknown_document(&args.id));
        };
        let (excerpt, truncated) = cut_chars(&doc.text, EXCERPT_CHARS);
        let evidence = doc
            .fields
            .evidence
            .as_deref()
            .map(|evidence| cut_chars(evidence, EVIDENCE_CHARS).0);
        let mut answer = summary(doc);
        answer["evidence"] = json!(evidence);
        answer["excerpt"] = json!(excerpt);
        answer["excerpt_truncated"] = json!(truncated);
        ToolAnswer::result(answer)
    }

    fn check_rules(&self, args: &CheckRulesArgs) -> ToolAnswer {
        let Some(doc) = self.document(&args.doc_id) else {
            return ToolAnswer::error(unknown_document(&args.doc_id));
        };
        let Some(req) = self.requirement(&args.requirement_id) else {
            return ToolAnswer::error(unknown_requirement(&args.requirement_id));
        };
        let candidate = Candidate {
            hash: doc.hash.clone(),
            fields: doc.fields.clone(),
        };
        let check = check_requirement(req, &[candidate], self.as_of, self.owner);
        // Only this document's own checks. The set checks (count, months covered) judge
        // a whole selection: on one payslip of three they would fail and make the model
        // drop a good document. They run on the proposed plan in the verify step.
        let checks: Vec<Value> = check
            .per_candidate
            .first()
            .map(|results| results.iter().map(rule_json).collect())
            .unwrap_or_default();
        ToolAnswer::result(json!({
            "doc_id": doc.id,
            "requirement_id": req.id,
            "checks": checks,
        }))
    }

    fn propose_plan(&self, args: ProposePlanArgs) -> ToolAnswer {
        let mut seen_requirements = HashSet::new();
        let mut items = Vec::new();
        for item in args.items {
            if self.requirement(&item.requirement_id).is_none() {
                return ToolAnswer::error(unknown_requirement(&item.requirement_id));
            }
            if !seen_requirements.insert(item.requirement_id.clone()) {
                return ToolAnswer::error(format!(
                    "requirement `{}` is listed twice; give one item per requirement",
                    item.requirement_id
                ));
            }
            let mut hashes = Vec::new();
            for id in &item.doc_ids {
                match self.document(id) {
                    Some(doc) => hashes.push(doc.hash.clone()),
                    None => return ToolAnswer::error(unknown_document(id)),
                }
            }
            items.push(PlanItem {
                requirement_id: item.requirement_id,
                doc_ids: item.doc_ids,
                hashes,
                rationale: item.rationale,
            });
        }
        // Every required slot must be answered, even with an empty list, so a missing
        // slot is a choice the model made and not one it forgot.
        let missing: Vec<&str> = self
            .pack
            .requirements
            .iter()
            .filter(|req| !req.optional && !seen_requirements.contains(&req.id))
            .map(|req| req.id.as_str())
            .collect();
        if !missing.is_empty() {
            return ToolAnswer::error(format!(
                "the plan leaves out required requirement(s) {}; add an item for each, \
                 with an empty doc_ids list if no document fits",
                missing.join(", ")
            ));
        }
        ToolAnswer {
            text: sorted_json(&json!({ "accepted": true })).to_string(),
            plan: Some(items),
        }
    }
}

/// Reads a call's arguments into `T`. The error goes back to the model, which wrote the
/// arguments; it is never logged, since serde's message may quote them.
fn parse<T: for<'de> Deserialize<'de>>(arguments: &str) -> Result<T, ToolAnswer> {
    // Some models send `""` for a tool with no required arguments.
    let arguments = if arguments.trim().is_empty() {
        "{}"
    } else {
        arguments
    };
    serde_json::from_str(arguments)
        .map_err(|error| ToolAnswer::error(format!("bad arguments: {error}")))
}

fn unknown_document(id: &str) -> String {
    format!("unknown document id `{id}`; use an id from search_index")
}

fn unknown_requirement(id: &str) -> String {
    format!("unknown requirement id `{id}`; use an id from the pack")
}

/// The fields a search lists for one document. No text and no evidence: the evidence is
/// the classifier's quote from the document, so it only comes with `get_document`.
fn summary(doc: &PlanDoc) -> Value {
    let fields = &doc.fields;
    json!({
        "id": doc.id,
        "doc_type": fields.doc_type,
        "confidence": fields.confidence,
        "person_name": fields.person_name,
        "issue_date": fields.issue_date,
        "expiry_date": fields.expiry_date,
        "period_start": fields.period_start,
        "period_end": fields.period_end,
        "issuer": fields.issuer,
    })
}

/// The first `limit` characters of `text`, and whether any were cut. Counted in
/// characters, not bytes, so a cut never lands inside a multi-byte letter.
fn cut_chars(text: &str, limit: usize) -> (String, bool) {
    let cut: String = text.chars().take(limit).collect();
    let truncated = cut.len() < text.len();
    (cut, truncated)
}

/// One rule result as the model sees it. Built here rather than by deriving `Serialize`
/// on the rules types, so the rules module keeps no wire format of its own.
fn rule_json(result: &RuleResult) -> Value {
    json!({
        "check": result.check.name(),
        "outcome": result.outcome.name(),
        "reason": result.reason,
    })
}

/// `search_index` arguments. Every filter is optional; no filter lists every document.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    #[serde(default)]
    doc_types: Option<Vec<DocType>>,
    /// Matched, ignoring case, against the issuer, the person and the document text.
    /// Only ids and fields come back, never the text it matched.
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    date_range: Option<DateRange>,
    #[serde(default)]
    person: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DateRange {
    #[serde(default)]
    from: Option<NaiveDate>,
    #[serde(default)]
    to: Option<NaiveDate>,
}

impl SearchArgs {
    fn matches(&self, doc: &PlanDoc) -> bool {
        let fields = &doc.fields;
        if let Some(types) = &self.doc_types
            && !types.is_empty()
            && !types.contains(&fields.doc_type)
        {
            return false;
        }
        if let Some(person) = non_empty(&self.person)
            && !contains_ignoring_case(fields.person_name.as_deref().unwrap_or(""), person)
        {
            return false;
        }
        if let Some(text) = non_empty(&self.text) {
            let found = [
                fields.issuer.as_deref(),
                fields.person_name.as_deref(),
                Some(doc.text.as_str()),
            ]
            .into_iter()
            .flatten()
            .any(|haystack| contains_ignoring_case(haystack, text));
            if !found {
                return false;
            }
        }
        if let Some(range) = &self.date_range {
            // A document is in range when any of its dates is. One with no dates is not.
            let dates = [
                fields.issue_date,
                fields.expiry_date,
                fields.period_start,
                fields.period_end,
            ];
            let in_range = dates.into_iter().flatten().any(|date| {
                range.from.is_none_or(|from| date >= from) && range.to.is_none_or(|to| date <= to)
            });
            if !in_range {
                return false;
            }
        }
        true
    }
}

fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

fn contains_ignoring_case(haystack: &str, needle: &str) -> bool {
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GetDocumentArgs {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckRulesArgs {
    doc_id: String,
    requirement_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProposePlanArgs {
    items: Vec<ProposedItem>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProposedItem {
    requirement_id: String,
    doc_ids: Vec<String>,
    #[serde(default)]
    rationale: String,
}

/// The four tool definitions sent with every planner request.
pub fn tool_defs() -> Vec<ToolDef> {
    let doc_types: Vec<&str> = DocType::ALL.iter().map(|t| t.as_str()).collect();
    let date = json!({ "type": "string", "description": "YYYY-MM-DD" });
    vec![
        ToolDef {
            name: SEARCH_INDEX.to_string(),
            description: "Find the user's classified documents. Every filter is optional. \
                Returns ids and fields, never document text."
                .to_string(),
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "doc_types": {
                        "type": "array",
                        "items": { "type": "string", "enum": doc_types }
                    },
                    "text": {
                        "type": "string",
                        "description": "Words to find in the issuer, person or document text"
                    },
                    "date_range": {
                        "type": "object",
                        "additionalProperties": false,
                        "description": "Keeps documents with any date in the range",
                        "properties": { "from": date, "to": date }
                    },
                    "person": { "type": "string", "description": "Part of the person's name" }
                }
            }),
        },
        ToolDef {
            name: GET_DOCUMENT.to_string(),
            description: format!(
                "One document's fields and the first {EXCERPT_CHARS} characters of its text."
            ),
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["id"],
                "properties": { "id": { "type": "string" } }
            }),
        },
        ToolDef {
            name: CHECK_RULES.to_string(),
            description: "Run the pack's deterministic rules for one document against one \
                requirement. A `fail` is final."
                .to_string(),
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["doc_id", "requirement_id"],
                "properties": {
                    "doc_id": { "type": "string" },
                    "requirement_id": { "type": "string" }
                }
            }),
        },
        ToolDef {
            name: PROPOSE_PLAN.to_string(),
            description: "Give the plan: one item per requirement. Ends the task.".to_string(),
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["items"],
                "properties": {
                    "items": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["requirement_id", "doc_ids", "rationale"],
                            "properties": {
                                "requirement_id": { "type": "string" },
                                "doc_ids": { "type": "array", "items": { "type": "string" } },
                                "rationale": { "type": "string" }
                            }
                        }
                    }
                }
            }),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::planner::fixtures::*;

    /// Runs one call against the fixture pack and documents and returns its answer JSON.
    fn answer(
        documents: &[PlanDoc],
        name: &str,
        arguments: &str,
    ) -> (Value, Option<Vec<PlanItem>>) {
        let pack = pack();
        let owner = owner();
        let toolbox = Toolbox {
            pack: &pack,
            documents,
            as_of: as_of(),
            owner: &owner,
        };
        let result = toolbox.run(&call("call_1", name, arguments));
        (serde_json::from_str(&result.text).unwrap(), result.plan)
    }

    fn ids(answer: &Value) -> Vec<String> {
        answer["documents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|doc| doc["id"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn search_filters_by_type_person_date_and_text() {
        let docs = documents();
        let search = |args: &str| ids(&answer(&docs, SEARCH_INDEX, args).0);
        // No filter (or empty arguments) lists everything.
        assert_eq!(search("{}"), ["d1", "d2", "d3", "d4"]);
        assert_eq!(search(""), ["d1", "d2", "d3", "d4"]);
        assert_eq!(search(r#"{"doc_types": ["passport"]}"#), ["d1"]);
        assert_eq!(search(r#"{"person": "alex"}"#).len(), 4);
        assert!(search(r#"{"person": "Sam Other"}"#).is_empty());
        // February's payslip only: its dates are the only ones in range.
        assert_eq!(
            search(r#"{"date_range": {"from": "2026-02-01", "to": "2026-02-28"}}"#),
            ["d3"]
        );
        assert_eq!(search(r#"{"date_range": {"from": "2029-01-01"}}"#), ["d1"]);
        // Text matches the issuer or the document text, ignoring case.
        assert_eq!(search(r#"{"text": "passport office"}"#), ["d1"]);
        assert_eq!(search(r#"{"text": "MONTH 03"}"#), ["d4"]);
        // Filters combine.
        assert_eq!(
            search(
                r#"{"doc_types": ["payslip"], "text": "example ltd", "date_range": {"to": "2026-01-31"}}"#
            ),
            ["d2"]
        );
    }

    #[test]
    fn search_answers_carry_fields_but_no_text_or_evidence() {
        let docs = documents();
        let (found, plan) = answer(&docs, SEARCH_INDEX, r#"{"text": "payslip for month"}"#);
        assert!(plan.is_none());
        let text = found.to_string();
        assert!(!text.contains("Payslip for month"), "{text}");
        assert!(!text.contains("classifier quote"), "{text}");
        assert_eq!(found["documents"][0]["doc_type"], "payslip");
        assert_eq!(found["documents"][0]["period_end"], "2026-01-28");
        assert_eq!(found["more"], 0);
    }

    #[test]
    fn search_lists_at_most_the_limit_and_counts_the_rest() {
        let template = documents()[1].clone();
        let docs: Vec<PlanDoc> = (1..=MAX_SEARCH_RESULTS + 5)
            .map(|n| PlanDoc {
                id: format!("d{n}"),
                ..template.clone()
            })
            .collect();
        let (found, _) = answer(&docs, SEARCH_INDEX, "{}");
        assert_eq!(
            found["documents"].as_array().unwrap().len(),
            MAX_SEARCH_RESULTS
        );
        assert_eq!(found["more"], 5);
    }

    #[test]
    fn get_document_gives_fields_evidence_and_a_short_excerpt() {
        let docs = documents();
        let (doc, _) = answer(&docs, GET_DOCUMENT, r#"{"id": "d1"}"#);
        assert_eq!(doc["id"], "d1");
        assert_eq!(doc["doc_type"], "passport");
        assert_eq!(doc["evidence"], "classifier quote");
        assert_eq!(doc["excerpt"], "PASSPORT text of d1");
        assert_eq!(doc["excerpt_truncated"], false);

        let (missing, _) = answer(&docs, GET_DOCUMENT, r#"{"id": "d9"}"#);
        assert!(missing["error"].as_str().unwrap().contains("`d9`"));
    }

    #[test]
    fn the_excerpt_counts_characters_not_bytes() {
        // Two-byte letters: a byte cut at the limit would split one and panic.
        let text = "ж".repeat(EXCERPT_CHARS + 1);
        let (cut, truncated) = cut_chars(&text, EXCERPT_CHARS);
        assert_eq!(cut.chars().count(), EXCERPT_CHARS);
        assert!(truncated);
        let exact = "ж".repeat(EXCERPT_CHARS);
        assert_eq!(cut_chars(&exact, EXCERPT_CHARS), (exact.clone(), false));
    }

    #[test]
    fn long_evidence_is_cut_too() {
        let mut docs = documents();
        docs[0].fields.evidence = Some("quote ".repeat(EVIDENCE_CHARS));
        let (doc, _) = answer(&docs, GET_DOCUMENT, r#"{"id": "d1"}"#);
        let evidence = doc["evidence"].as_str().unwrap();
        assert_eq!(evidence.chars().count(), EVIDENCE_CHARS);
    }

    #[test]
    fn check_rules_gives_this_documents_own_checks_only() {
        let docs = documents();
        // One payslip of the three the slot needs: the set checks (count, months
        // covered) would fail here, so they are left for the verify step.
        let (result, _) = answer(
            &docs,
            CHECK_RULES,
            r#"{"doc_id": "d2", "requirement_id": "payslips"}"#,
        );
        let checks: Vec<&str> = result["checks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["check"].as_str().unwrap())
            .collect();
        assert_eq!(checks, ["doc_type"]);
        assert_eq!(result["checks"][0]["outcome"], "pass");

        let (passport, _) = answer(
            &docs,
            CHECK_RULES,
            r#"{"doc_id": "d1", "requirement_id": "passport"}"#,
        );
        let outcomes: Vec<(&str, &str)> = passport["checks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["check"].as_str().unwrap(), c["outcome"].as_str().unwrap()))
            .collect();
        assert_eq!(
            outcomes,
            [
                ("doc_type", "pass"),
                ("not_expired", "pass"),
                ("name_matches_owner", "pass")
            ]
        );
    }

    #[test]
    fn check_rules_uses_the_as_of_date_given() {
        let mut docs = documents();
        // Expires on the as-of date itself: not after it, so it fails.
        docs[0].fields.expiry_date = Some(as_of());
        let (result, _) = answer(
            &docs,
            CHECK_RULES,
            r#"{"doc_id": "d1", "requirement_id": "passport"}"#,
        );
        assert_eq!(result["checks"][1]["check"], "not_expired");
        assert_eq!(result["checks"][1]["outcome"], "fail");
    }

    #[test]
    fn check_rules_refuses_unknown_ids() {
        let docs = documents();
        let (no_doc, _) = answer(
            &docs,
            CHECK_RULES,
            r#"{"doc_id": "d9", "requirement_id": "passport"}"#,
        );
        assert!(no_doc["error"].as_str().unwrap().contains("`d9`"));
        let (no_req, _) = answer(
            &docs,
            CHECK_RULES,
            r#"{"doc_id": "d1", "requirement_id": "visa"}"#,
        );
        assert!(no_req["error"].as_str().unwrap().contains("`visa`"));
    }

    #[test]
    fn propose_plan_maps_ids_to_hashes_and_allows_an_empty_slot() {
        let docs = documents();
        let (accepted, plan) = answer(
            &docs,
            PROPOSE_PLAN,
            r#"{"items": [
                {"requirement_id": "passport", "doc_ids": [], "rationale": "None valid."},
                {"requirement_id": "payslips", "doc_ids": ["d2"], "rationale": "One found."}
            ]}"#,
        );
        assert_eq!(accepted["accepted"], true);
        let plan = plan.unwrap();
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[1].hashes, ["hash-payslip-01"]);
        assert!(plan[0].hashes.is_empty());
        assert_eq!(plan[0].rationale, "None valid.");
    }

    #[test]
    fn propose_plan_refuses_a_plan_that_leaves_out_a_required_slot() {
        let docs = documents();
        let (refused, plan) = answer(
            &docs,
            PROPOSE_PLAN,
            r#"{"items": [{"requirement_id": "passport", "doc_ids": ["d1"], "rationale": "a"}]}"#,
        );
        assert!(plan.is_none());
        let error = refused["error"].as_str().unwrap();
        assert!(
            error.contains("leaves out required requirement(s) payslips"),
            "{error}"
        );
    }

    #[test]
    fn an_optional_slot_may_be_left_out_of_the_plan() {
        let mut pack = pack();
        pack.requirements[1].optional = true;
        let owner = owner();
        let docs = documents();
        let toolbox = Toolbox {
            pack: &pack,
            documents: &docs,
            as_of: as_of(),
            owner: &owner,
        };
        let only_passport =
            r#"{"items": [{"requirement_id": "passport", "doc_ids": ["d1"], "rationale": "a"}]}"#;
        let result = toolbox.run(&call("call_1", PROPOSE_PLAN, only_passport));
        assert_eq!(result.plan.map(|items| items.len()), Some(1));
    }

    #[test]
    fn at_most_10_get_document_calls_are_answered_per_turn() {
        let pack = pack();
        let owner = owner();
        let docs = documents();
        let toolbox = Toolbox {
            pack: &pack,
            documents: &docs,
            as_of: as_of(),
            owner: &owner,
        };
        let mut calls: Vec<ToolCall> = (0..MAX_GET_DOCUMENT_PER_TURN + 2)
            .map(|n| call(&format!("get_{n}"), GET_DOCUMENT, r#"{"id": "d1"}"#))
            .collect();
        // Other tools do not count towards the limit and are still answered.
        calls.push(call("search", SEARCH_INDEX, "{}"));

        let answers: Vec<Value> = toolbox
            .run_turn(&calls)
            .iter()
            .map(|a| serde_json::from_str(&a.text).unwrap())
            .collect();

        assert_eq!(answers.len(), calls.len());
        for answer in &answers[..MAX_GET_DOCUMENT_PER_TURN] {
            assert_eq!(answer["id"], "d1");
        }
        for answer in &answers[MAX_GET_DOCUMENT_PER_TURN..MAX_GET_DOCUMENT_PER_TURN + 2] {
            assert!(
                answer["error"].as_str().unwrap().contains("at most 10"),
                "{answer}"
            );
        }
        assert!(answers.last().unwrap()["documents"].is_array());
    }

    #[test]
    fn propose_plan_refuses_a_requirement_listed_twice() {
        let docs = documents();
        let (refused, plan) = answer(
            &docs,
            PROPOSE_PLAN,
            r#"{"items": [
                {"requirement_id": "passport", "doc_ids": ["d1"], "rationale": "a"},
                {"requirement_id": "passport", "doc_ids": ["d1"], "rationale": "b"}
            ]}"#,
        );
        assert!(plan.is_none());
        assert!(refused["error"].as_str().unwrap().contains("listed twice"));
    }

    #[test]
    fn unknown_argument_keys_are_bad_arguments() {
        let docs = documents();
        let (refused, _) = answer(&docs, GET_DOCUMENT, r#"{"id": "d1", "path": "/tmp/x"}"#);
        assert!(
            refused["error"]
                .as_str()
                .unwrap()
                .starts_with("bad arguments:")
        );
    }

    #[test]
    fn tool_definitions_list_every_doc_type_for_search() {
        let defs = tool_defs();
        let search = defs.iter().find(|d| d.name == SEARCH_INDEX).unwrap();
        let listed = search.parameters["properties"]["doc_types"]["items"]["enum"]
            .as_array()
            .unwrap()
            .len();
        assert_eq!(listed, DocType::ALL.len());
    }
}
