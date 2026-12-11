//! One chat message on a background thread (spec §7): index and classify what's new, then
//! the agent answers or builds a pack. Events go to the panel over a channel.

use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use aidm_core::agent::{
    Agent, AgentError, AgentEvent, Answer, ChatTurn, Context as AgentContext, UndoProposal,
};
use aidm_core::db::IndexDb;
use aidm_core::packs::{Pack, Packs};
use aidm_core::picker::{classified_files, pick, preferred_paths, rules_plan};
use aidm_core::planner::load_documents;
use aidm_core::pricing::Pricing;
use aidm_core::provider::{ModelRole, Provider, ProviderConfig};
use aidm_core::rules::OwnerProfile;
use aidm_core::telemetry::{Step, TraceContext};
use aidm_core::verify::verify;
use anyhow::{Context as _, bail};
use chrono::NaiveDate;

use crate::classify_step::{Prepared, index_and_classify};
use crate::consent::{Consent, notice_gate};
use crate::meter::{SessionMeter, metered};
use crate::plan_card::{PlanCard, saved_card};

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
    pub packs_dir: PathBuf,
    pub owner: OwnerProfile,
    pub as_of: NaiveDate,
    /// The app's cache folder, for rendered PDF pages and converted HEIC images.
    pub cache_dir: PathBuf,
    pub config: ProviderConfig,
    /// The status bar's numbers; shared by every run of this app session.
    pub meter: Arc<SessionMeter>,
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
    let metered = metered(provider, input.meter.clone(), Arc::new(pricing.clone()));
    let gate = notice_gate(&metered, consent.clone(), stop.clone());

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

    send(Event::Status("Thinking".to_string()));
    let packs = Packs::open(&input.packs_dir).context("cannot read the packs folder")?;
    let agent = Agent {
        provider: &gate,
        role: input.config.role(ModelRole::Plan),
        classify: input.config.role(ModelRole::Classify),
        secondary: &input.config.secondary,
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
        }
        ControlFlow::Continue(())
    };

    let reply = match &input.request {
        Request::Pack(pack) => {
            let result =
                agent.build_pack_from(&db, &context, pack, documents, &trace, &mut on_event);
            match pack_or_fallback(result)? {
                PackOutcome::Stopped => return Ok(RunEnd::Stopped),
                PackOutcome::Planned(run) => {
                    // The model proposes; verify re-runs every rule and sets the status.
                    let plan = verify(pack, &run.plan, &run.documents, input.as_of, &input.owner)
                        .context("the plan could not be checked")?;
                    Reply {
                        text: run.text,
                        card: Some(saved_card(&mut db, pack, &plan, None)?),
                        links: Vec::new(),
                        undo: run.undo,
                    }
                }
                PackOutcome::RulesOnly(warning) => Reply {
                    text: String::new(),
                    card: Some(rules_card(&mut db, pack, input, warning)?),
                    links: Vec::new(),
                    undo: None,
                },
            }
        }
        Request::Question(question) => {
            let result = agent.ask(
                &db,
                &context,
                &input.history,
                question,
                &trace,
                &mut on_event,
            );
            let answer = match result {
                Ok(answer) => answer,
                Err(AgentError::Cancelled) => return Ok(RunEnd::Stopped),
                // A question has no rules-only answer. Only the error's own message is
                // shown; the provider's HTTP text may quote the request.
                Err(error) => bail!("{error}"),
            };
            answer_reply(&mut db, input, answer)?
        }
    };
    Ok(RunEnd::Replied(Box::new(reply)))
}

/// How a pack request's agent run ended.
enum PackOutcome {
    Planned(aidm_core::agent::PackRun),
    /// The agent gave no plan: the rules pick the files, with this warning on the card.
    RulesOnly(String),
    Stopped,
}

/// Sorts an agent error as the CLI does (spec §7 "Fallback chain"): a cancel or a replay
/// miss ends the run with no fallback; any other failure falls back to the rules.
fn pack_or_fallback(
    result: Result<aidm_core::agent::PackRun, AgentError>,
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

/// The rules-only picker's plan (as `aidm pack` without a model), saved for Apply.
fn rules_card(
    db: &mut IndexDb,
    pack: &Pack,
    input: &RunInput,
    warning: String,
) -> anyhow::Result<PlanCard> {
    let (offered, _) = classified_files(db).context("cannot read the index")?;
    let picks: Vec<_> = pack
        .requirements
        .iter()
        .map(|req| pick(req, &offered, input.as_of, &input.owner))
        .collect();
    let plan = rules_plan(pack, &picks, input.as_of);
    saved_card(db, pack, &plan, Some(warning))
}

/// A question's answer: its links, and a Plan card if the agent proposed a pack.
fn answer_reply(db: &mut IndexDb, input: &RunInput, answer: Answer) -> anyhow::Result<Reply> {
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
            Some(saved_card(db, &proposed.pack, &plan, None)?)
        }
        None => None,
    };
    let files = db.current_files().context("cannot read the index")?;
    let paths: Vec<(String, String)> = files
        .iter()
        .map(|f| (f.path.to_string_lossy().into_owned(), f.hash.clone()))
        .collect();
    // One path per document: the same copy the picker and the CLI show.
    let path_by_hash = preferred_paths(paths.iter().map(|(p, h)| (p.as_str(), h.as_str())));
    let links = answer
        .cited
        .iter()
        .filter_map(|doc| {
            let path = PathBuf::from(path_by_hash.get(&doc.hash)?);
            let name = path.file_name()?.to_string_lossy().into_owned();
            Some(FileLink {
                id: doc.id.clone(),
                name,
                path,
            })
        })
        .collect();
    Ok(Reply {
        text: answer.text,
        card,
        links,
        undo: answer.undo,
    })
}

#[cfg(test)]
mod tests;
