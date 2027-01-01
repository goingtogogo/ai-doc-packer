//! The agent's seven tools (spec §7.4). Errors come back as `{"error"}` so the model can fix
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

use crate::classify::dates::dates_in;
use crate::classify::{Classifier, DEFAULT_RETRY_BACKOFF};
use crate::db::{IndexDb, LoggedFileState};
use crate::index::file_name;
use crate::packs::{CUSTOM_PACK_ID, Pack, PackError, Packs, Requirement};
use crate::picker::{Offered, check_name, is_near_copy, pick};
use crate::planner::{Plan, PlanDoc, PlanItem};
use crate::pricing::Pricing;
use crate::provider::{Provider, RoleConfig, normalise_tool_arguments, sorted_json};
use crate::rules::set::{Candidate, check_requirement};
use crate::rules::{Outcome, OwnerProfile, RuleResult, plain_words};
use crate::telemetry::TraceContext;
use crate::types::DocType;
use crate::verify::{VerifiedItem, verify};

use super::cited_ids;

mod definitions;
pub use definitions::definitions;

mod args;
use args::{AskedFile, CheckArgs, IdArgs, NoArgs, ProposeArgs, ProposedItem, SearchArgs};

mod change;
use change::split_types;

mod reasons;
use reasons::{day, failed_checks, missing_months, why_empty};

pub const SEARCH_DOCUMENTS: &str = "search_documents";
pub const READ_DOCUMENT: &str = "read_document";
pub const CLASSIFY_DOCUMENT: &str = "classify_document";
pub const CHECK_PACK: &str = "check_pack";
pub const PROPOSE_PACK: &str = "propose_pack";
pub const CHANGE_PACK: &str = "change_pack";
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
    /// The ids its problems and changes name. With a problem, a reply may cite only these:
    /// a model put an unrelated document next to "your passport is missing".
    pub cites: Option<Vec<String>>,
}

/// The rationale of a slot the user wants empty: such a slot is no problem.
const LEFT_OUT: &str = "Left out, as you asked.";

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
    /// What the user wrote, to check that an exact file was really asked for.
    asked: String,
    /// Only the message being answered: an "instead" from earlier says nothing about now.
    message: String,
    /// The plan on the user's screen when they wrote, for `change_pack`.
    current: Option<Proposal>,
    /// The ids the last reply named: the user has already been asked to choose from these.
    offered_before: Vec<String>,
    /// Every date a tool has answered with: a date in the reply must be one of them.
    seen_dates: Mutex<HashSet<NaiveDate>>,
    /// Every tool answer so far, to know which documents the model was shown.
    answers: Mutex<Vec<String>>,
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
    pub asked: String,
    pub message: String,
    pub current: Option<Proposal>,
    pub offered_before: Vec<String>,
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
            asked: input.asked,
            message: input.message,
            current: input.current,
            offered_before: input.offered_before,
            seen_dates: Mutex::new(HashSet::new()),
            answers: Mutex::new(Vec::new()),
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
            CHANGE_PACK => parse(&arguments).map(|args| self.change_pack(&args)),
            UNDO_LAST_APPLY => parse(&arguments).map(|_: NoArgs| self.undo_last_apply()),
            other => Err(error(format!("unknown tool `{other}`"))),
        };
        // Sorted, so the text (part of the next request's cassette key) is the same in
        // every build: see `sorted_json`.
        let answer = sorted_json(&answer.unwrap_or_else(|error| error)).to_string();
        lock(&self.seen_dates).extend(dates_in(&answer));
        lock(&self.answers).push(answer.clone());
        answer
    }

    pub fn has_seen_dates(&self) -> bool {
        !lock(&self.seen_dates).is_empty()
    }

    /// True when a tool answer named this document.
    pub fn has_shown(&self, id: &str) -> bool {
        let pattern = format!("\"{id}\"");
        lock(&self.answers)
            .iter()
            .any(|answer| answer.contains(&pattern) || answer.contains(&format!("[{id}]")))
    }

    /// The dates in `reply` that no tool answered with and the user did not write.
    pub fn unknown_dates(&self, reply: &str) -> Vec<NaiveDate> {
        let seen = lock(&self.seen_dates);
        let asked = dates_in(&self.asked);
        dates_in(reply)
            .into_iter()
            .filter(|date| *date != self.as_of && !seen.contains(date) && !asked.contains(date))
            .collect()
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
            && let Some(note) = none_of_these_types(&args.types(), &documents)
        {
            answer["note"] = json!(note);
        } else if matches.is_empty()
            && let Some(note) = in_other_names(args, &documents, names_of)
        {
            answer["note"] = json!(note);
        } else if matches.len() > 1 && matches.iter().all(|doc| is_unchecked(doc.fields.doc_type)) {
            answer["note"] = json!(
                "Several documents fit. If the user wants one of them, do not choose: ask which \
                 one, naming each as [d3]."
            );
        } else if matches.is_empty() && args.has_text() {
            answer["note"] = json!(
                "No document has these words. If one of the types is what they asked about, search \
                 again with only doc_types: a receipt has the type `receipt`. If no type is, they \
                 have no such document: tell them so now."
            );
        }
        if args.doc_types.as_ref().is_some_and(|types| types.len() > 1) {
            answer["next"] = json!(
                "If they need these documents to give to someone, build a pack now: call \
                 propose_pack with every kind they listed in doc_types."
            );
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
        // Small models send both, or an empty list. The pack that was asked for wins.
        let asked = self
            .pack
            .as_ref()
            .filter(|pack| Some(&pack.id) == pack_id.as_ref());
        if let Some(pack) = asked {
            return Ok(pack.clone());
        }
        let doc_types = doc_types.as_ref().filter(|types| !types.is_empty());
        // With types listed, a pack id counts only if the user named that pack.
        let pack_id = pack_id
            .as_ref()
            .filter(|id| doc_types.is_none() || self.user_named_pack(id));
        let doc_types = doc_types.filter(|_| pack_id.is_none());
        match (pack_id, doc_types) {
            (Some(id), None) => match &self.packs {
                Some(packs) => packs.named(id).map_err(|e| error(e.to_string())),
                None => Err(error(format!("unknown pack `{id}`"))),
            },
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
            _ => Err(error("give a pack_id, or doc_types for a custom pack")),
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
        Ok(json!({
            "next": "This is only a check: the user sees no plan yet. If they asked for the \
                     pack, call propose_pack now with the same pack_id or doc_types.",
            "pack_id": pack.id,
            "as_of": self.as_of,
            "slots": slots,
        }))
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

    /// The checks of `req` on this one document alone.
    fn own_checks(&self, req: &Requirement, doc: &PlanDoc) -> Vec<RuleResult> {
        let candidate = Candidate {
            hash: doc.hash.clone(),
            fields: doc.fields.clone(),
        };
        check_requirement(req, &[candidate], self.as_of, &self.owner)
            .per_candidate
            .into_iter()
            .flatten()
            .collect()
    }

    /// True when no check of `req` on this one document fails.
    fn fits(&self, req: &Requirement, doc: &PlanDoc) -> bool {
        self.own_checks(req, doc)
            .iter()
            .all(|result| result.outcome != Outcome::Fail)
    }

    fn propose_pack(&self, args: ProposeArgs) -> Value {
        self.proposed(args).unwrap_or_else(|answer| answer)
    }

    fn proposed(&self, args: ProposeArgs) -> Result<Value, Value> {
        let documents = lock(&self.documents).clone();
        let Some(chosen) = &args.items else {
            return self.proposed_by_rules(args, &documents);
        };
        let files: Vec<String> = args
            .files
            .iter()
            .map(|file| file.id().to_string())
            .collect();
        let doc_types = args
            .doc_types
            .as_deref()
            .map(|types| split_types(&self.meant(types)).0);
        let (pack, file_items) =
            self.pack_with_files(&args.pack_id, &doc_types, &files, &documents)?;
        let items = self.plan_items(&pack, chosen, file_items, &documents)?;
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
            cites: None,
        });
        Ok(json!({ "accepted": true, "slots": slots }))
    }

    /// The rules fill every slot; `files` holds the exact files the user asked for.
    fn proposed_by_rules(&self, args: ProposeArgs, documents: &[PlanDoc]) -> Result<Value, Value> {
        let (types, photo_id) =
            split_types(&self.meant(args.doc_types.as_deref().unwrap_or_default()));
        let no_types = types.is_empty();
        let types = Some(types);
        // "My rental pack, they need ID too" is still the rental pack.
        let named_pack = args.pack_id.as_ref().is_some_and(|id| {
            self.user_named_pack(id) || self.pack.as_ref().is_some_and(|pack| &pack.id == id)
        });
        let mut base = if no_types && !named_pack && (photo_id || args.pack_id.is_none()) {
            None
        } else {
            Some(self.pack(&args.pack_id, &types)?)
        };
        if photo_id
            && base.as_ref().is_none_or(|pack| pack.id == CUSTOM_PACK_ID)
            && let Some(packs) = &self.packs
        {
            let slot = packs.photo_id().map_err(|e| error(e.to_string()))?;
            let empty = Pack {
                id: CUSTOM_PACK_ID.to_string(),
                name: String::new(),
                requirements: Vec::new(),
            };
            base = Some(packs.with_slot(&base.unwrap_or(empty), slot));
        }
        let custom = base.as_ref().is_none_or(|pack| pack.id == CUSTOM_PACK_ID);
        let slots = base
            .as_ref()
            .map_or(Vec::new(), |pack| pack.requirements.clone());
        if let Some(unknown) = args
            .leave_out
            .iter()
            .find(|id| !slots.iter().any(|req| &req.id == *id))
        {
            let known: Vec<&str> = slots.iter().map(|req| req.id.as_str()).collect();
            return Err(error(format!(
                "unknown slot `{unknown}` in leave_out; the slots are {}",
                known.join(", ")
            )));
        }

        let mut extra = self.asked_files(&args.files, documents)?;
        let mut items = Vec::new();
        for req in &slots {
            items.push(if args.leave_out.contains(&req.id) {
                plan_item(req, &[], LEFT_OUT)
            } else {
                self.filled_slot(req, custom, &mut extra, documents)
            });
        }
        let (pack, file_items) = self.with_file_slots(base, &extra)?;
        items.extend(file_items);
        self.accept(pack, items, args.target, documents, &[])
    }

    /// The exact files the user asked for. An answer instead, if the user did not write the
    /// words given for one, or if another file fits those words as well.
    fn asked_files(
        &self,
        files: &[AskedFile],
        documents: &[PlanDoc],
    ) -> Result<Vec<PlanDoc>, Value> {
        let mut found = Vec::new();
        for file in files {
            let doc = find_document(documents, file.id())?;
            if let AskedFile::Quoted { id, user_words } = file {
                if !self.user_said(user_words) {
                    return Err(error(format!(
                        "the user did not write \"{user_words}\", so they did not ask for `{id}`. \
                         The rules already choose the pack's files: call again without `{id}`"
                    )));
                }
                if let Some(question) = self.which_one(doc, user_words, documents) {
                    return Err(question);
                }
            }
            // A small model lists the same file twice; it still goes in once.
            if !found.contains(doc) {
                found.push(doc.clone());
            }
        }
        Ok(found)
    }

    /// The question to ask when `words` fit other files as well as `doc`. Only for types no
    /// rule checks, and only once: after it, the user's answer decides.
    fn which_one(&self, doc: &PlanDoc, words: &str, documents: &[PlanDoc]) -> Option<Value> {
        if !is_unchecked(doc.fields.doc_type) || self.offered_before.contains(&doc.id) {
            return None;
        }
        let words = plain_words(words);
        let fit = |doc: &PlanDoc| {
            let names = self.names.get(&doc.hash).map_or(&[][..], Vec::as_slice);
            let known = plain_words(&format!("{} {}", doc.text, names.join(" ")));
            words.iter().filter(|word| known.contains(word)).count()
        };
        let same: Vec<&PlanDoc> = documents
            .iter()
            .filter(|other| other.fields.doc_type == doc.fields.doc_type)
            .filter(|other| fit(other) >= fit(doc))
            .collect();
        if same.len() < 2 {
            return None;
        }
        let listed: Vec<String> = same
            .iter()
            .map(|doc| match doc.fields.issue_date {
                Some(date) => format!("[{}] from {}", doc.id, day(date)),
                None => format!("[{}]", doc.id),
            })
            .collect();
        Some(json!({
            "done": false,
            "next_step": "make no plan yet: ask the user which one they mean, naming each as here",
            "these_fit": listed,
        }))
    }

    /// `base` with a slot for each file no other slot took.
    fn with_file_slots(
        &self,
        base: Option<Pack>,
        files: &[PlanDoc],
    ) -> Result<(Pack, Vec<PlanItem>), Value> {
        if base.is_none() && files.is_empty() {
            return Err(error(
                "a pack needs pack_id, doc_types or files. If you found nothing the user asked \
                 for, say so in your reply and stop",
            ));
        }
        if let Some(pack) = &base
            && files.is_empty()
        {
            return Ok((pack.clone(), Vec::new()));
        }
        let Some(packs) = &self.packs else {
            return Err(error("exact files are not available here"));
        };
        let types: Vec<DocType> = files.iter().map(|doc| doc.fields.doc_type).collect();
        let pack = packs
            .with_files(base, &types)
            .map_err(|e| error(e.to_string()))?;
        let slots = pack.requirements.iter().filter(|req| req.by_file);
        let items = slots
            .zip(files)
            .map(|(req, doc)| {
                plan_item(
                    req,
                    &[doc],
                    "Added as an exact file. Check that it is the right one.",
                )
            })
            .collect();
        Ok((pack, items))
    }

    /// Checks the plan, puts it on the user's screen and tells the model what to write.
    fn accept(
        &self,
        pack: Pack,
        items: Vec<PlanItem>,
        target: Option<String>,
        documents: &[PlanDoc],
        changed: &[String],
    ) -> Result<Value, Value> {
        let slots = self.verified_slots(&pack, items.clone(), documents)?;
        let mut problems = Vec::new();
        for ((req, slot), item) in pack.requirements.iter().zip(&slots).zip(&items) {
            if slot["status"] == "ok" || item.rationale == LEFT_OUT {
                continue;
            }
            problems.push(json!({
                "slot": req.label,
                "status": slot["status"],
                "why": self.why(req, item, slot, documents),
            }));
        }
        let answer = finished_plan(&pack, &slots, &problems, changed);
        let named = cited_ids(&format!("{} {changed:?}", json!(problems)));
        *lock(&self.proposal) = Some(Proposal {
            pack,
            items,
            target,
            cites: (!problems.is_empty()).then_some(named),
        });
        Ok(answer)
    }

    /// Why a slot is not ok, in sentences for the user.
    fn why(
        &self,
        req: &Requirement,
        item: &PlanItem,
        slot: &Value,
        documents: &[PlanDoc],
    ) -> Vec<String> {
        let chosen: Vec<&PlanDoc> = item
            .hashes
            .iter()
            .filter_map(|hash| documents.iter().find(|doc| &doc.hash == hash))
            .collect();
        if chosen.is_empty() {
            let picked = pick(req, &self.offered, self.as_of, &self.owner);
            return why_empty(req, &picked, documents, &self.owner);
        }
        if slot["status"] == "not_checked" {
            return chosen
                .iter()
                .map(|doc| {
                    format!(
                        "our rules cannot check a file like [{}], so the user should make sure \
                         it is the right one",
                        doc.id
                    )
                })
                .collect();
        }
        if let Some(months) = missing_months(req, &chosen, self.as_of) {
            return vec![months];
        }
        let failed: Vec<String> = chosen
            .iter()
            .flat_map(|doc| failed_checks(doc, &self.own_checks(req, doc), &self.owner))
            .collect();
        if !failed.is_empty() {
            return failed;
        }
        slot["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|warning| warning["reason"].as_str().map(String::from))
            .collect()
    }

    /// True when the user wrote a word of the pack's id, such as "visa" for `uk-visa`. "UK"
    /// does not count: "my UK passport" asks for no visa pack.
    fn user_named_pack(&self, id: &str) -> bool {
        let said = plain_words(&self.asked);
        plain_words(id)
            .iter()
            .any(|word| word != "uk" && said.contains(word))
    }

    /// True when every word of `quote` is in what the user wrote.
    fn user_said(&self, quote: &str) -> bool {
        let said = plain_words(&self.asked);
        let quote = plain_words(quote);
        !quote.is_empty() && quote.iter().all(|word| said.contains(word))
    }

    /// The rules' choice for one slot, or the exact files the user asked for if they pass the
    /// slot's checks. A file used here is taken out of `extra`.
    fn filled_slot(
        &self,
        req: &Requirement,
        custom: bool,
        extra: &mut Vec<PlanDoc>,
        documents: &[PlanDoc],
    ) -> PlanItem {
        let picked = pick(req, &self.offered, self.as_of, &self.owner);
        let chosen: Vec<&PlanDoc> = picked
            .chosen
            .iter()
            .filter_map(|(o, _)| documents.iter().find(|doc| doc.hash == o.candidate.hash))
            .collect();
        // A named pack may need three payslips; a list the user wrote means only their file.
        let replaces = custom || (req.count == 1 && chosen.len() <= 1);
        let mut asked: Vec<PlanDoc> = Vec::new();
        extra.retain(|doc| {
            let used = if let Some(kept) = chosen.iter().find(|kept| self.same_document(kept, doc))
            {
                (*kept).clone()
            } else if replaces
                && req.doc_types.contains(&doc.fields.doc_type)
                && self.fits(req, doc)
            {
                doc.clone()
            } else {
                return true;
            };
            asked.push(used);
            false
        });
        if replaces && !asked.is_empty() {
            let asked: Vec<&PlanDoc> = asked.iter().collect();
            return plan_item(req, &asked, "The file you asked for.");
        }
        plan_item(req, &chosen, "Chosen by the pack's rules.")
    }

    /// A photo of a document and its PDF count as one: the rules keep the better copy.
    fn same_document(&self, a: &PlanDoc, b: &PlanDoc) -> bool {
        let offered = |doc: &PlanDoc| self.offered.iter().find(|o| o.candidate.hash == doc.hash);
        match (offered(a), offered(b)) {
            (Some(a), Some(b)) => is_near_copy(a, b),
            _ => a.hash == b.hash,
        }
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

/// Said when `person` is all that hid the documents: the bank prints "MR J FIXTURE" for
/// Jordan Fixture, and the model told the user they had no statement.
fn in_other_names<'a>(
    args: &SearchArgs,
    documents: &'a [PlanDoc],
    names_of: impl Fn(&PlanDoc) -> &'a [String],
) -> Option<String> {
    let found: Vec<String> = documents
        .iter()
        .filter(|doc| args.is_for_a_similar_name(doc))
        .filter(|doc| args.matches_apart_from_person(doc, names_of(doc)))
        .take(MAX_SEARCH_RESULTS)
        .filter_map(|doc| Some(format!("[{}] {}", doc.id, doc.fields.person_name.as_ref()?)))
        .collect();
    (!found.is_empty()).then(|| {
        format!(
            "None in that name, but these fit in another name: {}. It may be a short form of \
             the same name: tell the user which name is on the document.",
            found.join(", ")
        )
    })
}

fn find_document<'a>(documents: &'a [PlanDoc], id: &str) -> Result<&'a PlanDoc, Value> {
    documents.iter().find(|doc| doc.id == id).ok_or_else(|| {
        error(format!(
            "unknown document id `{id}`; use an id from search_documents"
        ))
    })
}

/// Types no rule checks, so nothing but the user can tell two of them apart.
fn is_unchecked(doc_type: DocType) -> bool {
    matches!(doc_type, DocType::Receipt | DocType::Other)
}

fn plan_item(req: &Requirement, docs: &[&PlanDoc], rationale: &str) -> PlanItem {
    PlanItem {
        requirement_id: req.id.clone(),
        doc_ids: docs.iter().map(|doc| doc.id.clone()).collect(),
        hashes: docs.iter().map(|doc| doc.hash.clone()).collect(),
        rationale: rationale.to_string(),
    }
}

/// The answer to an accepted plan. It says the job is done and what to write: with only
/// `accepted` and the slots' data, a small model sent the same plan again.
fn finished_plan(pack: &Pack, slots: &[Value], problems: &[Value], changed: &[String]) -> Value {
    let mut files = json!({});
    for (req, slot) in pack.requirements.iter().zip(slots) {
        files[&req.label] = slot["doc_ids"].clone();
    }
    let reply = match (changed.is_empty(), problems.is_empty()) {
        (true, true) => "one short sentence: the pack is ready",
        (false, true) => "one short sentence that says what `changed`",
        (true, false) => "one to three short sentences: tell the user the `why` of each problem",
        (false, false) => {
            "one to three short sentences: what `changed`, then the `why` of each problem"
        }
    };
    let mut answer = json!({
        "done": true,
        "plan_on_screen": true,
        "next_step": "reply to the user, with no tool call",
        "reply": reply,
        "files": files,
        "problems": problems,
    });
    if !changed.is_empty() {
        answer["changed"] = json!(changed);
    }
    answer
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
