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
use serde_json::json;

use crate::db::{DbError, IndexDb};
use crate::packs::{Pack, Packs};
use crate::picker::classified_files;
use crate::planner::{Plan, PlanDoc, load_documents};
use crate::pricing::Pricing;
use crate::provider::{Provider, RoleConfig, sorted_json};
use crate::rules::OwnerProfile;
use crate::telemetry::{Step, TraceContext};

pub use engine::{AgentError, AgentEvent, MAX_TURNS};
pub use tools::UndoProposal;

use engine::Engine;
use tools::{ClassifySetup, Session, SessionInput, rig_tools};

/// The agent's system prompt. Built into the binary so a missing file can never change
/// what is sent; a new prompt is a new file (`v3.md`) and a new version id.
pub const AGENT_PROMPT: &str = include_str!("../../../prompts/agent/v3.md");

/// Recorded in every request, trace and cassette key built from `AGENT_PROMPT`.
pub const AGENT_PROMPT_VERSION: &str = "agent-v3";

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
    /// Used by the rules only; the name is never sent to the model.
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
        let session = self.session(db, context, Some(pack.clone()), documents, trace)?;
        let message = pack_message(pack, context.as_of);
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
        let session = self.session(db, context, None, load_documents(db)?, trace)?;
        let message = format!("As of {}.\n\n{question}", context.as_of);
        let scope = cassette_scope(context, "");
        let history = history
            .iter()
            .flat_map(|turn| {
                [
                    Message::user(turn.user.clone()),
                    Message::assistant(turn.assistant.clone()),
                ]
            })
            .collect();
        let request = Request {
            message,
            history,
            scope,
        };
        let finished = self.run(db, &session, request, trace, on_event)?;
        let documents = session.documents();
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
        pack: Option<Pack>,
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
            pack,
            packs: context.packs.cloned(),
            as_of: context.as_of,
            owner: context.owner.clone(),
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

/// The task for a pack request: the pack's requirements and the as-of date. Ids, labels,
/// types and rule names only; the owner profile is never sent (the rules check names).
fn pack_message(pack: &Pack, as_of: NaiveDate) -> String {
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
    let task = sorted_json(&json!({
        "pack_id": pack.id,
        "pack": pack.name,
        "as_of": as_of,
        "requirements": requirements,
    }));
    format!("Build this pack. Call propose_pack when done.\n\n{task:#}")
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

/// Keeps runs apart: the owner name is never sent, so two owners send identical requests.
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
