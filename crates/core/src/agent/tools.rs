//! The agent's six tools (spec §7.4). Errors come back as `{"error"}` so the model can fix
//! its next call. No tool returns a path or copies a file: copying needs the user's click.

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use chrono::NaiveDate;
use rig_core::message::ToolName;
use rig_core::tool::{DynamicTool, ToolOutput};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::classify::{Classifier, DEFAULT_RETRY_BACKOFF};
use crate::db::{IndexDb, LoggedFileState};
use crate::index::file_name;
use crate::packs::{Pack, PackError, Packs, Requirement};
use crate::picker::{Offered, check_name, pick};
use crate::planner::{Plan, PlanDoc, PlanItem};
use crate::pricing::Pricing;
use crate::provider::{Provider, RoleConfig, normalise_tool_arguments, sorted_json};
use crate::rules::set::{Candidate, check_requirement};
use crate::rules::{Outcome, OwnerProfile, RuleResult};
use crate::telemetry::TraceContext;
use crate::types::DocType;
use crate::verify::{VerifiedItem, verify};

mod definitions;
pub use definitions::definitions;

mod args;
use args::{CheckArgs, IdArgs, NoArgs, ProposeArgs, ProposedItem, SearchArgs};

pub const SEARCH_DOCUMENTS: &str = "search_documents";
pub const READ_DOCUMENT: &str = "read_document";
pub const CLASSIFY_DOCUMENT: &str = "classify_document";
pub const CHECK_PACK: &str = "check_pack";
pub const PROPOSE_PACK: &str = "propose_pack";
pub const UNDO_LAST_APPLY: &str = "undo_last_apply";

/// The most characters of a document's text `read_document` returns: enough for a title,
/// names and dates, without sending a whole statement.
pub const EXCERPT_CHARS: usize = 1500;

/// The most characters of the classifier's `evidence` (its quote from the document).
pub const EVIDENCE_CHARS: usize = 200;

/// The most documents one search lists, so one broad search cannot fill the prompt.
pub const MAX_SEARCH_RESULTS: usize = 50;

/// The most `read_document` calls answered in one run. Each sends up to `EXCERPT_CHARS`
/// of the user's text to the provider, so this caps how much one message can send.
pub const MAX_READS_PER_RUN: usize = 20;

/// What `classify_document` needs: the classify chain's models and where its traces go.
pub(crate) struct ClassifySetup {
    pub provider: Provider,
    pub primary: RoleConfig,
    pub secondary: RoleConfig,
    pub pricing: Pricing,
    pub trace: TraceContext,
}

/// An undo the model proposed with `undo_last_apply`. Nothing is removed until the user
/// confirms it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UndoProposal {
    /// The apply to undo (`docpack undo <operation_id>`).
    pub operation_id: i64,
    /// Copies it made that are not yet undone.
    pub files: usize,
}

/// The plan `propose_pack` accepted. The last valid proposal of a run wins.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Proposal {
    pub pack: Pack,
    pub items: Vec<PlanItem>,
    /// Where the user asked for the pack to go, as they wrote it. Never used to copy.
    pub target: Option<String>,
}

/// Everything the tools share during one run.
pub(crate) struct Session {
    documents: Mutex<Vec<PlanDoc>>,
    /// Every classified file, for the rules-only picker in `check_pack`.
    offered: Vec<Offered>,
    /// Each document's file names by hash, for `search_documents` to match. Never answered:
    /// the model sees ids only.
    names: HashMap<String, Vec<String>>,
    /// The pack the user asked for, if any. `check_pack` and `propose_pack` find it by id
    /// even when it is a custom pack or there is no packs folder.
    pack: Option<Pack>,
    packs: Option<Packs>,
    as_of: NaiveDate,
    owner: OwnerProfile,
    /// The tools' own connection, since rig runs tools on its threads. `None` for an
    /// in-memory index: classify and undo then answer with an error.
    db: Option<Mutex<IndexDb>>,
    classify: ClassifySetup,
    proposal: Mutex<Option<Proposal>>,
    undo_proposal: Mutex<Option<UndoProposal>>,
    reads: Mutex<usize>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The inputs a session is built from.
pub(crate) struct SessionInput {
    pub documents: Vec<PlanDoc>,
    pub offered: Vec<Offered>,
    pub pack: Option<Pack>,
    pub packs: Option<Packs>,
    pub as_of: NaiveDate,
    pub owner: OwnerProfile,
    pub db: Option<IndexDb>,
    pub classify: ClassifySetup,
}

impl Session {
    pub fn new(input: SessionInput) -> Session {
        let mut names: HashMap<String, Vec<String>> = HashMap::new();
        for file in &input.offered {
            let name = file_name(Path::new(&file.path));
            names
                .entry(file.candidate.hash.clone())
                .or_default()
                .push(name);
        }
        Session {
            names,
            documents: Mutex::new(input.documents),
            offered: input.offered,
            pack: input.pack,
            packs: input.packs,
            as_of: input.as_of,
            owner: input.owner,
            db: input.db.map(Mutex::new),
            classify: input.classify,
            proposal: Mutex::new(None),
            undo_proposal: Mutex::new(None),
            reads: Mutex::new(0),
        }
    }

    pub fn proposal(&self) -> Option<Proposal> {
        lock(&self.proposal).clone()
    }

    pub fn undo_proposal(&self) -> Option<UndoProposal> {
        *lock(&self.undo_proposal)
    }

    pub fn documents(&self) -> Vec<PlanDoc> {
        lock(&self.documents).clone()
    }

    /// Runs one call. Never fails: every problem becomes an error answer.
    pub fn run(&self, name: &str, arguments: &Value) -> String {
        // Models write doc types loosely ("Passport", "bank statement"); the rules match
        // exact names.
        let arguments = normalise_tool_arguments(&arguments.to_string());
        let answer = match name {
            SEARCH_DOCUMENTS => parse(&arguments).map(|args| self.search(&args)),
            READ_DOCUMENT => parse(&arguments).map(|args| self.read(&args)),
            CLASSIFY_DOCUMENT => parse(&arguments).map(|args| self.classify(&args)),
            CHECK_PACK => parse(&arguments).map(|args| self.check_pack(&args)),
            PROPOSE_PACK => parse(&arguments).map(|args| self.propose_pack(args)),
            UNDO_LAST_APPLY => parse(&arguments).map(|_: NoArgs| self.undo_last_apply()),
            other => Err(error(format!("unknown tool `{other}`"))),
        };
        // Sorted, so the text (part of the next request's cassette key) is the same in
        // every build: see `sorted_json`.
        sorted_json(&answer.unwrap_or_else(|error| error)).to_string()
    }

    fn document(&self, id: &str) -> Result<PlanDoc, Value> {
        find_document(&lock(&self.documents), id).cloned()
    }

    fn search(&self, args: &SearchArgs) -> Value {
        let documents = lock(&self.documents);
        let names_of = |doc: &PlanDoc| self.names.get(&doc.hash).map_or(&[][..], Vec::as_slice);
        let matches: Vec<&PlanDoc> = documents
            .iter()
            .filter(|doc| args.matches(doc, names_of(doc)))
            .collect();
        let listed: Vec<Value> = matches
            .iter()
            .take(MAX_SEARCH_RESULTS)
            .map(|doc| {
                let mut listed = summary(doc);
                let in_name = args.words_in_name(names_of(doc));
                if !in_name.is_empty() {
                    listed["name_match"] = json!(in_name);
                }
                if args.is_whole_name(names_of(doc)) {
                    listed["whole_name"] = json!(true);
                }
                listed
            })
            .collect();
        let more = matches.len().saturating_sub(MAX_SEARCH_RESULTS);
        let mut answer = json!({ "documents": listed, "more": more });
        if matches.is_empty()
            && let Some(types) = &args.doc_types
            && let Some(note) = none_of_these_types(types, &documents)
        {
            answer["note"] = json!(note);
        }
        answer
    }

    fn read(&self, args: &IdArgs) -> Value {
        {
            let mut reads = lock(&self.reads);
            if *reads >= MAX_READS_PER_RUN {
                return error(format!(
                    "at most {MAX_READS_PER_RUN} read_document calls are answered per message"
                ));
            }
            *reads += 1;
        }
        let doc = match self.document(&args.id) {
            Ok(doc) => doc,
            Err(answer) => return answer,
        };
        let (excerpt, truncated) = cut_chars(&doc.text, EXCERPT_CHARS);
        let evidence = doc
            .fields
            .evidence
            .as_deref()
            .map(|evidence| cut_chars(evidence, EVIDENCE_CHARS).0);
        let mut answer = summary(&doc);
        answer["evidence"] = json!(evidence);
        answer["excerpt"] = json!(excerpt);
        answer["excerpt_truncated"] = json!(truncated);
        answer
    }

    /// Classifies one document again through the classify chain (spec §7.3), stores the
    /// result and answers with the new fields.
    fn classify(&self, args: &IdArgs) -> Value {
        let doc = match self.document(&args.id) {
            Ok(doc) => doc,
            Err(answer) => return answer,
        };
        let setup = &self.classify;
        let classifier = Classifier {
            provider: &setup.provider,
            primary: &setup.primary,
            secondary: &setup.secondary,
            pricing: &setup.pricing,
            retry_backoff: DEFAULT_RETRY_BACKOFF,
        };
        let Some(db) = &self.db else {
            return error("classifying again is not available here");
        };
        let db = lock(db);
        // No file name: the heuristic falls back to the text alone, and no name exists
        // in the agent's view of a document.
        let classified =
            classifier.classify(&db, &doc.hash, "", &doc.text, &setup.trace, &mut |_| {
                ControlFlow::Continue(())
            });
        drop(db);
        let classification = match classified {
            Ok(classification) => classification,
            Err(_) => return error("the document could not be classified again"),
        };
        let mut documents = lock(&self.documents);
        let mut answer = json!({});
        for stored in documents.iter_mut().filter(|d| d.hash == doc.hash) {
            stored.fields = classification.fields.clone();
            answer = summary(stored);
        }
        drop(documents);
        // A proposed plan has a slot, and so checks, for the old type.
        if classification.fields.doc_type != doc.fields.doc_type
            && lock(&self.proposal).take().is_some()
        {
            answer["note"] = json!(
                "The type changed, so the plan you proposed was dropped. Call check_pack and \
                 propose_pack again."
            );
        }
        answer["fallback_level"] = json!(classification.fallback_level);
        answer
    }

    /// The pack a call names: by id (the task's pack, else from the packs folder), or a
    /// custom pack from a list of types.
    fn pack(
        &self,
        pack_id: &Option<String>,
        doc_types: &Option<Vec<DocType>>,
    ) -> Result<Pack, Value> {
        match (pack_id, doc_types) {
            (Some(id), None) => {
                if let Some(pack) = self.pack.as_ref().filter(|pack| &pack.id == id) {
                    return Ok(pack.clone());
                }
                match &self.packs {
                    Some(packs) => packs.named(id).map_err(|e| error(e.to_string())),
                    None => Err(error(format!("unknown pack `{id}`"))),
                }
            }
            (None, Some(types)) => match &self.packs {
                Some(packs) => packs.custom(types).map_err(|e| match e {
                    PackError::NeedsExactFile { doc_type } => error(format!(
                        "leave `{doc_type}` out of doc_types: any such file would fit. Put the \
                         ids of the exact documents the user asked for in `files`"
                    )),
                    e => error(e.to_string()),
                }),
                None => Err(error("custom packs are not available here")),
            },
            _ => Err(error("give either pack_id or doc_types, not both")),
        }
    }

    /// The pack a call names plus a slot for each of its `files`, and those slots' items.
    /// Built here, not by the model, so each slot holds exactly the file asked for.
    fn pack_with_files(
        &self,
        pack_id: &Option<String>,
        doc_types: &Option<Vec<DocType>>,
        files: &[String],
        documents: &[PlanDoc],
    ) -> Result<(Pack, Vec<PlanItem>), Value> {
        let no_types = doc_types.as_ref().is_none_or(Vec::is_empty);
        if files.is_empty() && pack_id.is_none() && no_types {
            return Err(error(
                "a pack needs pack_id, doc_types or files. If you found nothing the user asked \
                 for, say so in your reply and stop",
            ));
        }
        if files.is_empty() {
            return Ok((self.pack(pack_id, doc_types)?, Vec::new()));
        }
        let base = if pack_id.is_none() && no_types {
            None
        } else {
            Some(self.pack(pack_id, doc_types)?)
        };
        let mut docs = Vec::new();
        for id in files {
            let doc = find_document(documents, id)?;
            if docs.iter().any(|known: &&PlanDoc| known.id == doc.id) {
                return Err(error(format!("`{id}` is in files twice")));
            }
            docs.push(doc);
        }
        let Some(packs) = &self.packs else {
            return Err(error("exact files are not available here"));
        };
        let types: Vec<DocType> = docs.iter().map(|doc| doc.fields.doc_type).collect();
        let pack = packs
            .with_files(base, &types)
            .map_err(|e| error(e.to_string()))?;
        let slots = pack.requirements.iter().filter(|req| req.by_file);
        let items = slots
            .zip(docs)
            .map(|(req, doc)| PlanItem {
                requirement_id: req.id.clone(),
                doc_ids: vec![doc.id.clone()],
                hashes: vec![doc.hash.clone()],
                rationale: "Added as an exact file. Check that it is the right one.".to_string(),
            })
            .collect();
        Ok((pack, items))
    }

    /// Without `items`: what the rules alone would pick for each slot. With `items`: the
    /// rules run on that choice, as verify will run them.
    fn check_pack(&self, args: &CheckArgs) -> Value {
        self.checked_slots(args).unwrap_or_else(|answer| answer)
    }

    fn checked_slots(&self, args: &CheckArgs) -> Result<Value, Value> {
        let documents = lock(&self.documents).clone();
        let (pack, file_items) =
            self.pack_with_files(&args.pack_id, &args.doc_types, &args.files, &documents)?;
        let slots = match &args.items {
            None => {
                // The picker fills a slot by type, so a file slot is only verified.
                let verified = self.verified_slots(&pack, file_items, &documents)?;
                pack.requirements
                    .iter()
                    .zip(verified)
                    .map(|(req, verified)| match req.by_file {
                        true => verified,
                        false => self.picked_slot(req, &documents),
                    })
                    .collect()
            }
            Some(items) => {
                let items = self.plan_items(&pack, items, file_items, &documents)?;
                self.verified_slots(&pack, items, &documents)?
            }
        };
        Ok(json!({ "pack_id": pack.id, "as_of": self.as_of, "slots": slots }))
    }

    /// One slot as the rules-only picker fills it, by document id.
    fn picked_slot(&self, req: &Requirement, documents: &[PlanDoc]) -> Value {
        let picked = pick(req, &self.offered, self.as_of, &self.owner);
        let id_of = |hash: &str| {
            documents
                .iter()
                .find(|doc| doc.hash == hash)
                .map(|doc| doc.id.clone())
        };
        let chosen: Vec<Value> = picked
            .chosen
            .iter()
            .filter_map(|(o, _)| id_of(&o.candidate.hash))
            .map(Value::String)
            .collect();
        let rejected: Vec<Value> = picked
            .rejected
            .iter()
            .filter_map(|r| {
                id_of(&r.offered.candidate.hash)
                    .map(|id| json!({ "id": id, "because": r.code, "message": r.message }))
            })
            .collect();
        let checks: Vec<Value> = picked.set_checks.iter().map(rule_json).collect();
        let mut slot = json!({
            "requirement_id": req.id,
            "label": req.label,
            "status": picked.status.as_str(),
            "chosen": chosen,
            "rejected": rejected,
            "checks": checks,
        });
        if let Some(note) = none_of_these_types(&req.doc_types, documents) {
            slot["note"] = json!(note);
        }
        slot
    }

    fn verified_slots(
        &self,
        pack: &Pack,
        items: Vec<PlanItem>,
        documents: &[PlanDoc],
    ) -> Result<Vec<Value>, Value> {
        let plan = Plan { items, turns: 0 };
        let verified = verify(pack, &plan, documents, self.as_of, &self.owner)
            .map_err(|e| error(e.to_string()))?;
        Ok(verified
            .items
            .iter()
            .map(|item| {
                let doc_ids = plan
                    .items
                    .iter()
                    .find(|planned| planned.requirement_id == item.requirement_id)
                    .map(|planned| planned.doc_ids.as_slice())
                    .unwrap_or_default();
                verified_json(item, doc_ids)
            })
            .collect())
    }

    /// The model's items as plan items (known requirements, known ids, one item each), then
    /// `file_items`.
    fn plan_items(
        &self,
        pack: &Pack,
        items: &[ProposedItem],
        file_items: Vec<PlanItem>,
        documents: &[PlanDoc],
    ) -> Result<Vec<PlanItem>, Value> {
        let mut seen = HashSet::new();
        let mut plan = Vec::new();
        for item in items {
            if file_items
                .iter()
                .any(|file| file.requirement_id == item.requirement_id)
            {
                return Err(error(format!(
                    "`{}` is filled from `files`; give it no item",
                    item.requirement_id
                )));
            }
            let Some(req) = pack
                .requirements
                .iter()
                .find(|req| req.id == item.requirement_id)
            else {
                return Err(error(format!(
                    "unknown requirement id `{}`; use an id from the pack",
                    item.requirement_id
                )));
            };
            if !seen.insert(item.requirement_id.clone()) {
                return Err(error(format!(
                    "requirement `{}` is listed twice; give one item per requirement",
                    item.requirement_id
                )));
            }
            let mut hashes = Vec::new();
            for id in &item.doc_ids {
                let doc = find_document(documents, id)?;
                if file_items.iter().any(|file| file.doc_ids.contains(id)) {
                    let fix = if self.fits(req, doc) {
                        "keep it in the slot and take it out of `files`"
                    } else {
                        "it fails that slot's checks, so keep it in `files` and out of the slot"
                    };
                    return Err(error(format!(
                        "`{id}` is in `files` and in `{}`: {fix}",
                        item.requirement_id
                    )));
                }
                hashes.push(doc.hash.clone());
            }
            plan.push(PlanItem {
                requirement_id: item.requirement_id.clone(),
                doc_ids: item.doc_ids.clone(),
                hashes,
                rationale: item.rationale.clone(),
            });
        }
        plan.extend(file_items);
        Ok(plan)
    }

    /// True when no check of `req` on this one document fails.
    fn fits(&self, req: &Requirement, doc: &PlanDoc) -> bool {
        let candidate = Candidate {
            hash: doc.hash.clone(),
            fields: doc.fields.clone(),
        };
        check_requirement(req, &[candidate], self.as_of, &self.owner)
            .per_candidate
            .iter()
            .flatten()
            .all(|result| result.outcome != Outcome::Fail)
    }

    fn propose_pack(&self, args: ProposeArgs) -> Value {
        self.proposed(args).unwrap_or_else(|answer| answer)
    }

    fn proposed(&self, args: ProposeArgs) -> Result<Value, Value> {
        let documents = lock(&self.documents).clone();
        let (pack, file_items) =
            self.pack_with_files(&args.pack_id, &args.doc_types, &args.files, &documents)?;
        let items = self.plan_items(&pack, &args.items, file_items, &documents)?;
        // Every required slot must be answered, even with an empty list, so a missing
        // slot is a choice the model made and not one it forgot.
        let missing: Vec<&str> = pack
            .requirements
            .iter()
            .filter(|req| !req.optional && !items.iter().any(|i| i.requirement_id == req.id))
            .map(|req| req.id.as_str())
            .collect();
        if !missing.is_empty() {
            return Err(error(format!(
                "the plan leaves out required requirement(s) {}; add an item for each, \
                 with an empty doc_ids list if no document fits",
                missing.join(", ")
            )));
        }
        let slots = self.verified_slots(&pack, items.clone(), &documents)?;
        *lock(&self.proposal) = Some(Proposal {
            pack,
            items,
            target: args.target,
        });
        Ok(json!({ "accepted": true, "slots": slots }))
    }

    /// Proposes undoing the newest apply (spec §7.7). It removes nothing: the user must
    /// confirm, and then the app or `docpack undo` does it. Answers with counts, never paths.
    fn undo_last_apply(&self) -> Value {
        let Some(db) = &self.db else {
            return error("undo is not available here");
        };
        let db = lock(db);
        let files = match db.latest_apply() {
            Ok(Some(id)) => db
                .operation_files(id)
                .map(|files| (id, files.unwrap_or_default())),
            Ok(None) => return error("nothing has been applied, so there is nothing to undo"),
            Err(error) => Err(error),
        };
        let Ok((operation_id, files)) = files else {
            return error("the operations log could not be read");
        };
        let still_there = files
            .iter()
            .filter(|file| file.state == LoggedFileState::Created)
            .count();
        if still_there == 0 {
            return error("the last apply was already undone");
        }
        *lock(&self.undo_proposal) = Some(UndoProposal {
            operation_id,
            files: still_there,
        });
        json!({
            "proposed": true,
            "files": still_there,
            "removed": 0,
            "note": "Nothing was removed. The user is asked to confirm the undo; tell them so.",
        })
    }
}

/// Said plainly when no document has any of `types`: without it, models kept searching for
/// a missing document until the turn limit and never proposed a plan (#134).
fn none_of_these_types(types: &[DocType], documents: &[PlanDoc]) -> Option<String> {
    if types.is_empty()
        || documents
            .iter()
            .any(|doc| types.contains(&doc.fields.doc_type))
    {
        return None;
    }
    let names: Vec<&str> = types.iter().map(|t| t.as_str()).collect();
    Some(format!(
        "No document is classified as {}. In a pack, give this slot an empty doc_ids list.",
        names.join(" or ")
    ))
}

fn find_document<'a>(documents: &'a [PlanDoc], id: &str) -> Result<&'a PlanDoc, Value> {
    documents.iter().find(|doc| doc.id == id).ok_or_else(|| {
        error(format!(
            "unknown document id `{id}`; use an id from search_documents"
        ))
    })
}

fn error(message: impl Into<String>) -> Value {
    json!({ "error": message.into() })
}

/// Reads a call's arguments into `T`. The error goes back to the model, which wrote the
/// arguments; it is never logged, since serde's message may quote them.
fn parse<T: for<'de> Deserialize<'de>>(arguments: &str) -> Result<T, Value> {
    let arguments = if arguments.trim().is_empty() || arguments == "null" {
        "{}"
    } else {
        arguments
    };
    serde_json::from_str(arguments).map_err(|e| error(format!("bad arguments: {e}")))
}

/// The fields a search lists for one document. No text and no evidence: the evidence is
/// the classifier's quote from the document, so it only comes with `read_document`.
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

fn rule_json(result: &RuleResult) -> Value {
    json!({
        "check": check_name(result.check).0,
        "outcome": result.outcome.name(),
        "reason": result.reason,
    })
}

/// `doc_ids`: the item's ids in the model's order. A warning about one file names its id,
/// so the model can drop that document instead of guessing from a position.
fn verified_json(item: &VerifiedItem, doc_ids: &[String]) -> Value {
    let warnings: Vec<Value> = item
        .warnings
        .iter()
        .map(|w| {
            let doc_id = w.file.and_then(|n| doc_ids.get(n.checked_sub(1)?));
            json!({
                "check": w.check,
                "outcome": w.outcome.name(),
                "reason": w.reason,
                "file": w.file,
                "doc_id": doc_id,
            })
        })
        .collect();
    json!({
        "requirement_id": item.requirement_id,
        "doc_ids": doc_ids,
        "status": item.status.as_str(),
        "warnings": warnings,
    })
}

/// The six tools as rig tools, each answering through `session`. A call runs on rig's
/// blocking pool: `classify_document` makes model calls of its own, which block.
pub(crate) fn rig_tools(session: &Arc<Session>) -> Vec<DynamicTool> {
    definitions()
        .into_iter()
        .filter_map(|(name, description, parameters)| {
            let tool_name = ToolName::new(name).ok()?;
            let session = session.clone();
            Some(DynamicTool::new(
                tool_name,
                description,
                parameters,
                move |arguments| {
                    let session = session.clone();
                    Box::pin(async move {
                        let answer =
                            tokio::task::spawn_blocking(move || session.run(name, &arguments))
                                .await
                                .unwrap_or_else(|_| error("the tool stopped").to_string());
                        Ok(ToolOutput::text(answer))
                    })
                },
            ))
        })
        .collect()
}
