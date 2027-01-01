//! One chat message on a background thread (spec §7): index and classify what's new, then
//! the agent answers or builds a pack. Events go to the panel over a channel.

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use anyhow::{Context as _, bail};
use chrono::NaiveDate;
use doc_packer_core::agent::{
    Agent, AgentError, AgentEvent, Answer, Chat, ChatTurn, Context as AgentContext, ProposedPack,
    UndoProposal, shown_text,
};
use doc_packer_core::db::IndexDb;
use doc_packer_core::packs::{Pack, Packs};
use doc_packer_core::picker::{classified_files, pick, preferred_file_paths, rules_plan};
use doc_packer_core::planner::{Plan, PlanDoc, PlanItem, load_documents};
use doc_packer_core::pricing::Pricing;
use doc_packer_core::provider::{ModelRole, Provider, ProviderError};
use doc_packer_core::rules::OwnerProfile;
use doc_packer_core::telemetry::{Step, TraceContext};
use doc_packer_core::verify::verify;

use crate::classify_step::{ClassifySetup, Prepared, index_and_classify};
use crate::consent::{Consent, send_gate};
use crate::indexer::FilesToLabel;
use crate::meter::metered;
use crate::plan_card::{PlanCard, file_names, saved_card};

/// What the background thread tells the panel, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// What the run is doing, for the line above the chat ("Indexing").
    Status(String),
    /// Classifying: `done` of `total` files that needed it.
    Progress { done: usize, total: usize },
    /// Markdown that is not the agent's, e.g. what classifying found.
    Note(String),
    /// A piece of the agent's streamed text.
    Text(String),
    /// The agent called this tool: shown as a step (spec §6).
    Tool(String),
    /// The answer so far had a wrong date: hide it, a corrected one follows.
    TakeBack,
    /// Each document's file name by id, sent before the agent starts: the chat shows
    /// the name where the agent writes `[d3]`.
    FileNames(HashMap<String, String>),
}

/// What the user sent: their words, and the pack when they clicked a pack button.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub text: String,
    pack: Option<Pack>,
}

impl Message {
    /// Typed text always goes to the agent, which decides whether to propose a pack.
    pub fn typed(text: String) -> Message {
        Message { text, pack: None }
    }

    pub fn button(pack: &Pack) -> Message {
        Message {
            text: format!("Build my {} pack", pack.name),
            pack: Some(pack.clone()),
        }
    }

    /// Typed in the text box, not a pack button.
    pub fn is_typed(&self) -> bool {
        self.pack.is_none()
    }

    pub fn request(&self) -> Request {
        match &self.pack {
            Some(pack) => Request::Pack(pack.clone()),
            None => Request::Question(self.text.clone()),
        }
    }
}

/// What the agent is asked to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// A pack button: the agent builds that pack, and the rules pick the files if the
    /// agent gives no plan.
    Pack(Pack),
    /// Typed text: a question, a pack request, a follow-up. A pack the agent proposes
    /// comes back as a Plan card. No rules fallback.
    Question(String),
}

/// Everything one message needs, gathered on the UI thread before it starts.
pub struct RunInput {
    pub db_path: PathBuf,
    /// Every folder the user added: core drops index rows outside the folders it is given.
    pub folders: Vec<PathBuf>,
    pub request: Request,
    /// The conversation so far, oldest first.
    pub history: Vec<ChatTurn>,
    /// The last plan the user was shown, so "leave out the letter" can change it.
    pub plan: Option<ProposedPack>,
    pub packs_dir: PathBuf,
    pub owner: OwnerProfile,
    pub as_of: NaiveDate,
    pub classify: ClassifySetup,
    /// Which unlabelled files this message may send.
    pub files: FilesToLabel,
}

/// How a message ended when it did not fail.
#[derive(Debug, Clone, PartialEq)]
pub enum RunEnd {
    // Boxed: a reply is large and `Stopped` is empty.
    Replied(Box<Reply>),
    /// The user pressed Stop. Anything classified so far stays stored.
    Stopped,
}

/// The agent's answer, and what the panel shows under it.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    /// The agent's last text; empty when the rules picked the files instead.
    pub text: String,
    pub card: Option<PlanCard>,
    /// The documents the answer cites, to open or show in Finder.
    pub links: Vec<FileLink>,
    /// An undo the agent proposed: done only if the user clicks to confirm.
    pub undo: Option<UndoProposal>,
    /// The plan on `card`, for the next message to change.
    pub plan: Option<ProposedPack>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileLink {
    /// The id the answer uses, e.g. `d3`.
    pub id: String,
    pub name: String,
    pub path: PathBuf,
}

/// Runs one message. Blocking: call it on a background thread. `stop` is the Stop
/// button. Per-file problems are reported as notes and the run goes on.
pub fn run_message(
    input: &RunInput,
    provider: &Provider,
    consent: &Arc<Consent>,
    stop: &Arc<AtomicBool>,
    events: &Sender<Event>,
) -> anyhow::Result<RunEnd> {
    // Re-indexing with no folders would empty the index.
    if input.folders.is_empty() {
        bail!("add a folder first (⌘O)");
    }
    let send = |event: Event| {
        // The panel is gone (window closed): nobody to tell, the run just goes on.
        let _ = events.send(event);
    };
    let pricing = Pricing::bundled().context("cannot read the bundled prices")?;
    // The gate asks before the meter counts, so a request the user refused is never counted.
    let metered = metered(
        provider,
        input.classify.meter.clone(),
        Arc::new(pricing.clone()),
    );
    let on_this_mac = input.classify.local_model.is_some();
    let gate = send_gate(&metered, on_this_mac, consent.clone(), stop.clone());

    let mut db = IndexDb::open(&input.db_path)
        .with_context(|| format!("cannot open index database {}", input.db_path.display()))?;
    match index_and_classify(input, &gate, &pricing, &mut db, stop, &send)? {
        Prepared::Stopped => return Ok(RunEnd::Stopped),
        Prepared::Ready(Some(note)) => send(Event::Note(note)),
        Prepared::Ready(None) => {}
    }
    let documents = load_documents(&db).context("cannot read the classified documents")?;
    if documents.is_empty() {
        bail!("no classified documents yet");
    }
    let files = document_files(&db, &documents)?;
    let names: HashMap<String, String> = files
        .iter()
        .map(|file| (file.id.clone(), file.name.clone()))
        .collect();
    send(Event::FileNames(names.clone()));

    send(Event::Status("Thinking".to_string()));
    let packs = Packs::open(&input.packs_dir).context("cannot read the packs folder")?;
    let agent = Agent {
        provider: &gate,
        role: input.classify.config.role(ModelRole::Plan),
        classify: input.classify.config.role(ModelRole::Classify),
        secondary: &input.classify.config.secondary,
        pricing: &pricing,
    };
    let context = AgentContext {
        packs: Some(&packs),
        as_of: input.as_of,
        owner: &input.owner,
    };
    let trace = TraceContext::new_run(Step::Agent);
    let mut on_event = |event: AgentEvent| {
        if stop.load(Ordering::Relaxed) {
            return ControlFlow::Break(());
        }
        match event {
            AgentEvent::Text("") => {}
            AgentEvent::Text(text) => send(Event::Text(text.to_string())),
            AgentEvent::ToolCall(name) => send(Event::Tool(name.to_string())),
            AgentEvent::TakeBack => send(Event::TakeBack),
        }
        ControlFlow::Continue(())
    };

    let reply = match &input.request {
        Request::Pack(pack) => {
            let result =
                agent.build_pack_from(&db, &context, pack, documents, &trace, &mut on_event);
            // Stop may come after the agent's time limit, while its last tool finishes.
            if stop.load(Ordering::Relaxed) {
                return Ok(RunEnd::Stopped);
            }
            match pack_or_fallback(result)? {
                PackOutcome::Stopped => {
                    input.classify.check_still_running(stop)?;
                    return Ok(RunEnd::Stopped);
                }
                PackOutcome::Planned(run) => {
                    // The model proposes; verify re-runs every rule and sets the status.
                    let plan = verify(pack, &run.plan, &run.documents, input.as_of, &input.owner)
                        .context("the plan could not be checked")?;
                    let card = saved_card(&mut db, pack, &plan, None)?;
                    Reply {
                        text: run.text,
                        card: Some(named_rationales(card, &names)),
                        links: Vec::new(),
                        undo: run.undo,
                        plan: Some(shown_plan(pack, run.plan)),
                    }
                }
                PackOutcome::RulesOnly(warning) => {
                    let (card, plan) = rules_card(&mut db, pack, input, warning)?;
                    Reply {
                        text: String::new(),
                        card: Some(card),
                        links: Vec::new(),
                        undo: None,
                        plan: Some(plan),
                    }
                }
            }
        }
        Request::Question(question) => {
            let chat = Chat {
                history: &input.history,
                plan: input.plan.as_ref(),
            };
            let result =
                agent.ask_about_plan(&db, &context, &chat, question, &trace, &mut on_event);
            if stop.load(Ordering::Relaxed) {
                return Ok(RunEnd::Stopped);
            }
            let answer = match result {
                Ok(answer) => answer,
                Err(AgentError::Cancelled) => {
                    input.classify.check_still_running(stop)?;
                    return Ok(RunEnd::Stopped);
                }
                Err(error) if on_this_mac && is_refused(&error) => bail!(
                    "This chat is too long for the AI on this Mac. Click New chat and ask again"
                ),
                // A question has no rules-only answer. Only the error's own message is
                // shown; the provider's HTTP text may quote the request.
                Err(error) => bail!("{error}"),
            };
            answer_reply(&mut db, input, answer, &files, &names)?
        }
    };
    Ok(RunEnd::Replied(Box::new(reply)))
}

/// The one request `llama-server` refuses is one longer than it can read.
fn is_refused(error: &AgentError) -> bool {
    matches!(
        error,
        AgentError::Provider {
            source: ProviderError::Http { status: 400, .. },
            ..
        }
    )
}

/// How a pack request's agent run ended.
enum PackOutcome {
    Planned(doc_packer_core::agent::PackRun),
    /// The agent gave no plan: the rules pick the files, with this warning on the card.
    RulesOnly(String),
    Stopped,
}

/// Sorts an agent error as the CLI does (spec §7 "Fallback chain"): a cancel or a replay
/// miss ends the run with no fallback; any other failure falls back to the rules.
fn pack_or_fallback(
    result: Result<doc_packer_core::agent::PackRun, AgentError>,
) -> anyhow::Result<PackOutcome> {
    match result {
        Ok(run) => Ok(PackOutcome::Planned(run)),
        Err(AgentError::Cancelled) => Ok(PackOutcome::Stopped),
        // A stale cassette must say so, not hide behind the rules.
        Err(error @ AgentError::ReplayMiss(_)) => bail!("{error}"),
        Err(AgentError::Db(error)) => Err(anyhow::Error::new(error).context("the agent failed")),
        // No `_ =>` arm on purpose: a new agent error must be sorted by hand.
        Err(
            error @ (AgentError::Provider { .. }
            | AgentError::CutOff
            | AgentError::TurnLimit
            | AgentError::NoPlan
            | AgentError::Loop(_)),
        ) => Ok(PackOutcome::RulesOnly(format!(
            "The agent gave no plan ({error}), so the files were picked by the rules only."
        ))),
    }
}

/// The rules-only picker's plan (as `docpack pack` without a model), saved for Apply.
fn rules_card(
    db: &mut IndexDb,
    pack: &Pack,
    input: &RunInput,
    warning: String,
) -> anyhow::Result<(PlanCard, ProposedPack)> {
    let (offered, _) = classified_files(db).context("cannot read the index")?;
    let picks: Vec<_> = pack
        .requirements
        .iter()
        .map(|req| pick(req, &offered, input.as_of, &input.owner))
        .collect();
    let plan = rules_plan(pack, &picks, input.as_of);
    let items = plan
        .items
        .iter()
        .map(|item| PlanItem {
            requirement_id: item.requirement_id.clone(),
            doc_ids: Vec::new(),
            hashes: item.hashes.clone(),
            rationale: String::new(),
        })
        .collect();
    let shown = shown_plan(pack, Plan { items, turns: 0 });
    Ok((saved_card(db, pack, &plan, Some(warning))?, shown))
}

/// A plan kept for the next message. Without the documents: their text is read again then.
fn shown_plan(pack: &Pack, plan: Plan) -> ProposedPack {
    ProposedPack {
        pack: pack.clone(),
        plan,
        documents: Vec::new(),
        target: None,
    }
}

/// Each document's file, by the ids the agent uses: the same copy the picker and the CLI
/// show. A document whose file is gone has none.
fn document_files(db: &IndexDb, documents: &[PlanDoc]) -> anyhow::Result<Vec<FileLink>> {
    let files = db.current_files().context("cannot read the index")?;
    let path_by_hash = preferred_file_paths(&files);
    let names = file_names(db)?;
    let links = documents
        .iter()
        .filter_map(|doc| {
            let path = PathBuf::from(path_by_hash.get(&doc.hash)?);
            Some(FileLink {
                id: doc.id.clone(),
                name: names.get(&doc.hash)?.clone(),
                path,
            })
        })
        .collect();
    Ok(links)
}

/// The model writes the card's reasons too: shown like its answers, ids as file names.
fn named_rationales(mut card: PlanCard, names: &HashMap<String, String>) -> PlanCard {
    for item in &mut card.items {
        item.rationale = item.rationale.take().map(|text| shown_text(&text, names));
    }
    card
}

/// A question's answer: its links, and a Plan card if the agent proposed a pack.
fn answer_reply(
    db: &mut IndexDb,
    input: &RunInput,
    answer: Answer,
    files: &[FileLink],
    names: &HashMap<String, String>,
) -> anyhow::Result<Reply> {
    let card = match &answer.proposal {
        Some(proposed) => {
            let plan = verify(
                &proposed.pack,
                &proposed.plan,
                &proposed.documents,
                input.as_of,
                &input.owner,
            )
            .context("the plan could not be checked")?;
            let card = saved_card(db, &proposed.pack, &plan, None)?;
            Some(named_rationales(card, names))
        }
        None => None,
    };
    let links = answer
        .cited
        .iter()
        .filter_map(|doc| files.iter().find(|file| file.id == doc.id).cloned())
        .collect();
    Ok(Reply {
        text: answer.text,
        card,
        links,
        undo: answer.undo,
        plan: answer
            .proposal
            .map(|proposed| shown_plan(&proposed.pack, proposed.plan)),
    })
}

#[cfg(test)]
mod soak;
#[cfg(test)]
mod tests;
