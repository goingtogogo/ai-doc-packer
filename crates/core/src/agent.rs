//! The chat agent (spec §7.4, ADR 0007) on rig's loop, with tools we own. Verify re-runs
//! every rule on its plan, so nothing the model writes can clear a failed check.

mod engine;
#[cfg(test)]
mod tests;
pub mod tools;

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::sync::{Arc, LazyLock};

use chrono::NaiveDate;
use regex::{Captures, Regex};
use rig_core::message::Message;

use crate::classify::dates::dates_in;
use crate::db::{DbError, IndexDb};
use crate::packs::{Pack, Packs};
use crate::picker::classified_files;
use crate::planner::{Plan, PlanDoc, PlanItem, load_documents};
use crate::pricing::Pricing;
use crate::provider::{Provider, RoleConfig};
use crate::rules::{OwnerProfile, plain_words};
use crate::telemetry::{Step, TraceContext};

pub use engine::{AgentError, AgentEvent, MAX_TURNS};
pub use tools::UndoProposal;

use engine::Engine;
use tools::{ClassifySetup, Proposal, Session, SessionInput, rig_tools};

/// The agent's system prompt. Built into the binary so a missing file can never change
/// what is sent; a new prompt is a new file (`v5.md`) and a new version id.
pub const AGENT_PROMPT: &str = include_str!("../../../prompts/agent/v8.md");

/// Recorded in every request, trace and cassette key built from `AGENT_PROMPT`.
pub const AGENT_PROMPT_VERSION: &str = "agent-v8";

/// The models and prices one run uses.
pub struct Agent<'a> {
    pub provider: &'a Provider,
    /// The agent's own turns (the `plan` role).
    pub role: &'a RoleConfig,
    /// `classify_document`'s primary and secondary models (spec §7.3).
    pub classify: &'a RoleConfig,
    pub secondary: &'a RoleConfig,
    pub pricing: &'a Pricing,
}

/// What every run is judged against.
pub struct Context<'a> {
    /// For `check_pack` and `propose_pack` on another pack or a custom one. `None`: only
    /// the pack of a pack request can be checked.
    pub packs: Option<&'a Packs>,
    /// Every rule is judged on this date; the rules never read the clock.
    pub as_of: NaiveDate,
    /// The rules check names against it, and the model is told the name so "my" is clear.
    pub owner: &'a OwnerProfile,
}

/// A pack request's result: the plan to verify, and the agent's own words.
#[derive(Debug, Clone, PartialEq)]
pub struct PackRun {
    pub plan: Plan,
    /// The documents the plan's ids name, as `verify` needs them.
    pub documents: Vec<PlanDoc>,
    pub text: String,
    /// The folder the user named for the pack, as they wrote it, if any.
    pub target: Option<String>,
    /// An undo the model proposed. Never done here: only after the user confirms.
    pub undo: Option<UndoProposal>,
}

/// A question's answer and the documents it cites.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub text: String,
    /// Documents named in the answer as `[d3]`, in the order they first appear.
    pub cited: Vec<PlanDoc>,
    pub turns: usize,
    /// An undo the model proposed. Never done here: only after the user confirms.
    pub undo: Option<UndoProposal>,
    /// A pack the model proposed while answering ("a pack with my passport and e-visa",
    /// "use the newer bank statement"). Verify it before showing it.
    pub proposal: Option<ProposedPack>,
}

/// A plan `propose_pack` accepted during a question, with what `verify` needs.
#[derive(Debug, Clone, PartialEq)]
pub struct ProposedPack {
    /// The pack it is for: a shipped one, or a custom one (id `custom`).
    pub pack: Pack,
    pub plan: Plan,
    pub documents: Vec<PlanDoc>,
    /// The folder the user named for the pack, as they wrote it, if any.
    pub target: Option<String>,
}

/// One earlier exchange of the conversation, sent before a new question so the model can
/// follow up. Text only: tool calls and their answers are not kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatTurn {
    pub user: String,
    pub assistant: String,
}

/// What was said before a new question, and the plan now on the user's screen.
#[derive(Debug, Clone, Copy, Default)]
pub struct Chat<'a> {
    pub history: &'a [ChatTurn],
    pub plan: Option<&'a ProposedPack>,
}

impl Agent<'_> {
    /// Builds `pack` through the tools, ending with `propose_pack`. `db` must be a file: the
    /// tools open their own connection to it.
    pub fn build_pack(
        &self,
        db: &IndexDb,
        context: &Context,
        pack: &Pack,
        trace: &TraceContext,
        on_event: &mut dyn FnMut(AgentEvent) -> ControlFlow<()>,
    ) -> Result<PackRun, AgentError> {
        let documents = load_documents(db)?;
        self.build_pack_from(db, context, pack, documents, trace, on_event)
    }

    /// `build_pack` over `documents` already loaded (`load_documents`).
    pub fn build_pack_from(
        &self,
        db: &IndexDb,
        context: &Context,
        pack: &Pack,
        documents: Vec<PlanDoc>,
        trace: &TraceContext,
        on_event: &mut dyn FnMut(AgentEvent) -> ControlFlow<()>,
    ) -> Result<PackRun, AgentError> {
        let asked = Asked {
            pack: Some(pack.clone()),
            ..Asked::default()
        };
        let session = self.session(db, context, asked, documents, trace)?;
        let message = pack_message(pack, context);
        let scope = cassette_scope(context, &pack.id);
        let request = Request {
            message,
            history: Vec::new(),
            scope,
        };
        let finished = self.run(db, &session, request, trace, on_event)?;
        let proposal = session
            .proposal()
            // Every custom pack has the id `custom`: its slots must match too.
            .filter(|proposal| same_slots(&proposal.pack, pack))
            .ok_or(AgentError::NoPlan)?;
        Ok(PackRun {
            plan: Plan {
                items: proposal.items,
                turns: u32::try_from(finished.turns).unwrap_or(u32::MAX),
            },
            documents: session.documents(),
            text: finished.text,
            target: proposal.target,
            undo: session.undo_proposal(),
        })
    }

    /// Answers one question about the user's documents (spec §4, Flow B), after the
    /// conversation so far (`history`, oldest first; empty for a first question).
    pub fn ask(
        &self,
        db: &IndexDb,
        context: &Context,
        history: &[ChatTurn],
        question: &str,
        trace: &TraceContext,
        on_event: &mut dyn FnMut(AgentEvent) -> ControlFlow<()>,
    ) -> Result<Answer, AgentError> {
        let chat = Chat {
            history,
            plan: None,
        };
        self.ask_about_plan(db, context, &chat, question, trace, on_event)
    }

    /// `ask` while a plan is on the user's screen, so "leave out the letter" can change it.
    pub fn ask_about_plan(
        &self,
        db: &IndexDb,
        context: &Context,
        chat: &Chat,
        question: &str,
        trace: &TraceContext,
        on_event: &mut dyn FnMut(AgentEvent) -> ControlFlow<()>,
    ) -> Result<Answer, AgentError> {
        let documents = load_documents(db)?;
        let said: Vec<&str> = chat.history.iter().map(|turn| turn.user.as_str()).collect();
        let current = chat.plan.map(|plan| on_screen(plan, &documents));
        let plan_line = current
            .as_ref()
            .map(|plan| plan_message(plan, &documents))
            .unwrap_or_default();
        let asked = Asked {
            pack: None,
            said: format!("{} {question}", said.join(" ")),
            message: question.to_string(),
            current,
            offered_before: chat
                .history
                .last()
                .map(|turn| cited_ids(&turn.assistant))
                .unwrap_or_default(),
        };
        let session = self.session(db, context, asked, documents, trace)?;
        let message = format!(
            "{} After each fact, write the id of its document in square brackets, like [d3].{}{plan_line}\n\n{question}",
            who_and_when(context),
            id_hint(question),
        );
        let scope = cassette_scope(context, "");
        let history: Vec<Message> = chat
            .history
            .iter()
            .flat_map(|turn| {
                [
                    Message::user(turn.user.clone()),
                    Message::assistant(turn.assistant.clone()),
                ]
            })
            .collect();
        let request = Request {
            message: message.clone(),
            history: history.clone(),
            scope: scope.clone(),
        };
        let mut finished = self.run(db, &session, request, trace, on_event)?;
        let documents = session.documents();
        let wrong = wrong_dates(&session, chat.history, &finished.text);
        if !wrong.is_empty() {
            let correction = if session.has_seen_dates() {
                format!(
                    "Your answer says {}, but no document you looked at has that date. {} \
                     Write the answer to the user again with the right dates.",
                    wrong.join(" and "),
                    date_facts(&session, &finished.text, &documents)
                )
            } else {
                "You answered without looking at any document. Call `search_documents` first, \
                 then answer my message above."
                    .to_string()
            };
            if on_event(AgentEvent::TakeBack).is_break() {
                return Err(AgentError::Cancelled);
            }
            let mut history = history;
            history.push(Message::user(message));
            history.push(Message::assistant(finished.text.clone()));
            let request = Request {
                message: correction,
                history,
                scope,
            };
            match self.run(db, &session, request, trace, on_event) {
                Ok(again) => {
                    finished.text = again.text;
                    finished.turns += again.turns;
                }
                Err(error @ (AgentError::Cancelled | AgentError::ReplayMiss(_))) => {
                    return Err(error);
                }
                // The first answer stands, with its dates checked below: it may have a plan.
                Err(_) => {}
            }
            let still_wrong = wrong_dates(&session, chat.history, &finished.text);
            if !still_wrong.is_empty() {
                let facts = date_facts(&session, &finished.text, &session.documents());
                finished.text = if facts.is_empty() {
                    format!(
                        "{}\n\nPlease check {}: I did not find it in your documents.",
                        finished.text,
                        still_wrong.join(" and ")
                    )
                } else {
                    facts
                };
            }
        }
        if let Some(allowed) = session.proposal().and_then(|proposal| proposal.cites) {
            finished.text = keep_citations(&finished.text, &allowed);
        }
        let cited = cited_ids(&finished.text)
            .iter()
            .filter_map(|id| documents.iter().find(|doc| &doc.id == id).cloned())
            .collect();
        let proposal = session.proposal().map(|proposal| ProposedPack {
            pack: proposal.pack,
            plan: Plan {
                items: proposal.items,
                turns: u32::try_from(finished.turns).unwrap_or(u32::MAX),
            },
            documents: documents.clone(),
            target: proposal.target,
        });
        Ok(Answer {
            text: finished.text,
            cited,
            turns: finished.turns,
            undo: session.undo_proposal(),
            proposal,
        })
    }

    fn session(
        &self,
        db: &IndexDb,
        context: &Context,
        asked: Asked,
        documents: Vec<PlanDoc>,
        trace: &TraceContext,
    ) -> Result<Arc<Session>, AgentError> {
        let (offered, _) = classified_files(db)?;
        let tools_db = match db.reopen() {
            Ok(second) => Some(second),
            Err(DbError::InMemory) => None,
            Err(error) => return Err(error.into()),
        };
        Ok(Arc::new(Session::new(SessionInput {
            documents,
            offered,
            pack: asked.pack,
            packs: context.packs.cloned(),
            as_of: context.as_of,
            owner: context.owner.clone(),
            asked: asked.said,
            message: asked.message,
            current: asked.current,
            offered_before: asked.offered_before,
            db: tools_db,
            classify: ClassifySetup {
                provider: self.provider.clone(),
                primary: self.classify.clone(),
                secondary: self.secondary.clone(),
                pricing: self.pricing.clone(),
                trace: trace.next_step(Step::Classify),
            },
        })))
    }

    fn run(
        &self,
        db: &IndexDb,
        session: &Arc<Session>,
        request: Request,
        trace: &TraceContext,
        on_event: &mut dyn FnMut(AgentEvent) -> ControlFlow<()>,
    ) -> Result<engine::Finished, AgentError> {
        let engine = Engine {
            provider: self.provider,
            role: self.role,
            pricing: self.pricing,
            db,
            trace,
            prompt: AGENT_PROMPT,
            prompt_version: AGENT_PROMPT_VERSION,
            scope: Some(request.scope),
        };
        let tools = rig_tools(session);
        engine.run(
            request.message,
            request.history,
            |builder| builder.dynamic_tools(tools),
            on_event,
        )
    }
}

/// What the user asked for, as the tools need it.
#[derive(Default)]
struct Asked {
    pack: Option<Pack>,
    /// Everything the user wrote in this conversation.
    said: String,
    /// Only the message being answered now.
    message: String,
    current: Option<Proposal>,
    /// The ids the last reply named.
    offered_before: Vec<String>,
}

/// `plan` with today's ids: they can change between messages, the hashes do not.
fn on_screen(plan: &ProposedPack, documents: &[PlanDoc]) -> Proposal {
    let items = plan
        .plan
        .items
        .iter()
        .map(|item| {
            let docs: Vec<&PlanDoc> = item
                .hashes
                .iter()
                .filter_map(|hash| documents.iter().find(|doc| &doc.hash == hash))
                .collect();
            PlanItem {
                requirement_id: item.requirement_id.clone(),
                doc_ids: docs.iter().map(|doc| doc.id.clone()).collect(),
                hashes: docs.iter().map(|doc| doc.hash.clone()).collect(),
                rationale: item.rationale.clone(),
            }
        })
        .collect();
    Proposal {
        pack: plan.pack.clone(),
        items,
        target: plan.target.clone(),
        cites: None,
    }
}

/// Said next to the message: with the same rule in the prompt, a small model still read
/// past the word "id" and looked only for the payslips.
fn id_hint(question: &str) -> &'static str {
    if plain_words(question).iter().any(|word| word == "id") {
        " By \"ID\" they mean a photo ID: the type `photo_id`."
    } else {
        ""
    }
}

/// The plan as one line of the message: without it, the model rebuilt the pack from memory.
fn plan_message(plan: &Proposal, documents: &[PlanDoc]) -> String {
    let slots: Vec<String> = plan
        .items
        .iter()
        .map(|item| {
            let files: Vec<String> = documents
                .iter()
                .filter(|doc| item.hashes.contains(&doc.hash))
                .map(|doc| format!("{} {}", doc.fields.doc_type.as_str(), doc.id))
                .collect();
            let files = if files.is_empty() {
                "empty".to_string()
            } else {
                files.join(", ")
            };
            format!("{}: {files}", item.requirement_id)
        })
        .collect();
    format!(
        " The plan on their screen is `{}` ({}). If they want it changed, call `change_pack`.",
        plan.pack.id,
        slots.join("; ")
    )
}

/// The dates in `reply` that are in no tool answer and nowhere in the conversation: a small
/// model once wrote 2026 for a passport that expires in 2032.
fn wrong_dates(session: &Session, history: &[ChatTurn], reply: &str) -> Vec<String> {
    let said_before: Vec<NaiveDate> = history
        .iter()
        .flat_map(|turn| dates_in(&turn.assistant))
        .collect();
    session
        .unknown_dates(reply)
        .into_iter()
        .filter(|date| !said_before.contains(date))
        .map(|date| date.format("%-d %B %Y").to_string())
        .collect()
}

/// The dates of the documents `reply` cites, written by code. A document no tool showed is
/// left out: the model only made its id up. Empty if that leaves none.
fn date_facts(session: &Session, reply: &str, documents: &[PlanDoc]) -> String {
    let facts: Vec<String> = cited_ids(reply)
        .iter()
        .filter_map(|id| documents.iter().find(|doc| &doc.id == id))
        .filter(|doc| session.has_shown(&doc.id))
        .map(|doc| {
            let fields = &doc.fields;
            let dates: Vec<String> = [
                ("issued", fields.issue_date),
                ("expires", fields.expiry_date),
                ("from", fields.period_start),
                ("to", fields.period_end),
            ]
            .into_iter()
            .filter_map(|(name, date)| Some(format!("{name} {}", date?.format("%-d %B %Y"))))
            .collect();
            let kind = fields.doc_type.as_str().replace('_', " ");
            format!("{kind} [{}]: {}", doc.id, dates.join(", "))
        })
        .collect();
    if facts.is_empty() {
        return String::new();
    }
    format!("Your documents say: {}.", facts.join("; "))
}

/// `text` without the citations next to a problem that are not in `allowed`: a model put an
/// unrelated file next to "your passport is missing". A list of files keeps its citations.
fn keep_citations(text: &str, allowed: &[String]) -> String {
    text.split_inclusive(['.', '!', '?', '\n'])
        .map(|sentence| {
            let words = plain_words(sentence);
            let is_problem = ["missing", "no", "not", "expired", "old"]
                .iter()
                .any(|word| words.iter().any(|known| known == word));
            if is_problem && cited_ids(sentence).len() < 3 {
                without_other_ids(sentence, allowed)
            } else {
                sentence.to_string()
            }
        })
        .collect()
}

fn without_other_ids(sentence: &str, allowed: &[String]) -> String {
    CITATION
        .replace_all(sentence, |found: &Captures| {
            let ids: Vec<&str> = found[2]
                .split(',')
                .map(str::trim)
                .filter(|id| allowed.iter().any(|known| known == id))
                .collect();
            if ids.is_empty() {
                String::new()
            } else {
                format!("{}[{}]", &found[1], ids.join(", "))
            }
        })
        .into_owned()
}

/// What one run sends: the new message after the history, and its cassette scope.
struct Request {
    message: String,
    history: Vec<Message>,
    scope: String,
}

// Constant patterns, checked by the tests: `expect` cannot fail at run time.
/// A `[d3]` or `[ d3, d4 ]` citation: the spaces before it, then its ids.
static CITATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"([ \t]*)\[\s*(d\d+(?:\s*,\s*d\d+)*)\s*\]").expect("a constant pattern")
});

static ISO_DATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b\d{4}-\d{2}-\d{2}\b").expect("a constant pattern"));

/// The ids written as `[d3]` in `text`, each once, in order.
pub fn cited_ids(text: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for found in CITATION.captures_iter(text) {
        for id in found[2].split(',').map(str::trim) {
            if !ids.iter().any(|known| known == id) {
                ids.push(id.to_string());
            }
        }
    }
    ids
}

/// An answer as the user reads it: each `[d3]` becomes its file name from `names` (by
/// id), and dates are written as the file list writes them. An unknown id is dropped.
pub fn shown_text(text: &str, names: &HashMap<String, String>) -> String {
    let named = CITATION.replace_all(text, |found: &Captures| {
        let files: Vec<&str> = found[2]
            .split(',')
            .filter_map(|id| names.get(id.trim()).map(String::as_str))
            .collect();
        if files.is_empty() {
            String::new()
        } else {
            format!("{}{}", &found[1], files.join(", "))
        }
    });
    ISO_DATE
        .replace_all(&named, |found: &Captures| match found[0].parse() {
            Ok(date) => date_label(date),
            Err(_) => found[0].to_string(),
        })
        .into_owned()
}

/// "May 31, 2032": the app's file list and its answers write dates this way.
pub fn date_label(date: NaiveDate) -> String {
    date.format("%b %-d, %Y").to_string()
}

/// The first line of every message: the as-of date, and whose documents "my" means.
fn who_and_when(context: &Context) -> String {
    let name = context.owner.name.trim();
    if name.is_empty() {
        return format!("As of {}.", context.as_of);
    }
    format!("As of {}. The person asking is {name}.", context.as_of)
}

/// The task for a pack request. The rules fill the slots, so the pack's id is enough.
fn pack_message(pack: &Pack, context: &Context) -> String {
    format!(
        "{}\n\nBuild the pack \"{}\": call `propose_pack` with only `pack_id` \"{}\".",
        who_and_when(context),
        pack.name,
        pack.id
    )
}

/// What a cassette scope is hashed from. A struct, so its fields always serialize in
/// this order.
#[derive(serde::Serialize)]
struct ScopeInput<'a> {
    owner_name: &'a str,
    owner_aliases: &'a [String],
    pack_id: &'a str,
    as_of: NaiveDate,
}

/// The proposal is for the pack asked for: same id and the same slots in order.
fn same_slots(proposed: &Pack, asked: &Pack) -> bool {
    let ids =
        |pack: &Pack| -> Vec<String> { pack.requirements.iter().map(|r| r.id.clone()).collect() };
    proposed.id == asked.id && ids(proposed) == ids(asked)
}

/// Keeps runs apart: the aliases are never sent, so two owners could send identical requests.
/// Hashed, so no name lands in a cassette file.
fn cassette_scope(context: &Context, pack_id: &str) -> String {
    let input = ScopeInput {
        owner_name: &context.owner.name,
        owner_aliases: &context.owner.aliases,
        pack_id,
        as_of: context.as_of,
    };
    // Strings and a date always serialize; the empty fallback can't happen.
    let json = serde_json::to_string(&input).unwrap_or_default();
    blake3::hash(json.as_bytes()).to_hex().to_string()
}
