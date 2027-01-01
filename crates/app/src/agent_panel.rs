//! The chat panel (spec §6): one conversation per session, each message run on a
//! background thread. The window root owns settings, so a message only asks it to run.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use doc_packer_core::agent::{ChatTurn, ProposedPack};
use doc_packer_core::packs::{Pack, Packs};
use doc_packer_core::rules::OwnerProfile;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::text::TextViewState;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, ScrollHandle, Subscription, Task, Window,
};

use crate::backend::{Backend, MOCK_SCRIPT_ENV, PACKS_DIR_ENV, REPLAY_ENV, list_packs, packs_dir};
use crate::chat::Transcript;
use crate::consent::Consent;
use crate::local_model::LocalModel;
use crate::meter::{MeterStats, SessionMeter};
use crate::pipeline::{Event, Message, Reply};
use crate::plan_card::PlanCard;
use crate::settings::ModelChoice;

mod components;
pub(crate) mod file_ops;
mod run;
pub(crate) mod view;

/// The first-run notice's wording, from spec §11.
const PROVIDER_NOTICE: &str =
    "Sent to Nebius (processing location may vary; not retained when zero data retention is on)";

/// How often the panel takes new events from a running message.
const EVENT_TICK: Duration = Duration::from_millis(50);

/// Asks the window root to do something only it can.
pub enum PanelEvent {
    /// The user sent a message: the root checks the settings, then calls `start`.
    RunRequested(Message),
    /// A run ended; classifications may have changed, so the file list should reload.
    RunFinished,
    /// The user accepted the first-run notice: the root stores it so it never shows again.
    NoticeAcknowledged,
    /// The user refused the notice: the root stops a folder's classify run waiting on it.
    NoticeRefused,
    /// Apply, Export or Undo: the root checks no index run is going. Undo of `None` is ⌘Z;
    /// `Some` is an undo the agent proposed and the user confirmed.
    ApplyRequested,
    ExportRequested,
    UndoRequested(Option<i64>),
    /// The user typed their name in the chat's prompt: the root saves it. The waiting
    /// message follows as `RunRequested`.
    OwnerNamed(String),
    /// "Open" next to a file in an answer: show it in the preview column.
    OpenFile(PathBuf),
    /// The panel has a question, a problem or a result the user must see: the root opens the chat.
    NeedsUser,
}

/// What the root hands over to start a run.
#[derive(Debug)]
pub struct RunSettings {
    pub db_path: PathBuf,
    pub folders: Vec<PathBuf>,
    pub owner: OwnerProfile,
    /// The app data folder, where core's `provider.toml` lives.
    pub app_dir: PathBuf,
    pub model: ModelChoice,
    /// The first-run notice was accepted before (stored in `app.toml`).
    pub notice_acknowledged: bool,
}

/// How the last message ended.
enum Ending {
    Replied(Box<Reply>),
    Stopped,
    Failed(String),
    /// Not an error: why a message can't start yet, or what to do first.
    Notice(String),
}

pub struct AgentPanel {
    /// The whole conversation as markdown.
    markdown: Entity<TextViewState>,
    input: Entity<InputState>,
    /// The name field of the prompt shown when no owner name is set.
    owner_input: Entity<InputState>,
    /// The message waiting for the owner's name; the prompt shows while it is `Some`.
    /// Typed text stays in the text box, and Save sends what is there.
    pending_owner: Option<Message>,
    /// Keeps the newest text in view.
    scroll: ScrollHandle,
    packs: Vec<Pack>,
    /// Why the packs or the backend could not be set up; no message runs then.
    setup_error: Option<String>,
    backend: Backend,
    /// A mock that asks before sending, as live does.
    #[cfg(test)]
    asks_before_mock: bool,
    /// Qwen on this Mac; not started until a run needs it.
    local_model: LocalModel,
    /// The answer to the first-run notice that documents are sent to the provider.
    consent: Arc<Consent>,
    transcript: Transcript,
    /// The exchanges so far, sent with each question so follow-ups work.
    history: Vec<ChatTurn>,
    /// The last plan shown, for the next message to change.
    plan: Option<ProposedPack>,
    /// The message the current run answers, for the history.
    asked: String,
    /// The Stop button of the current run.
    stop: Arc<AtomicBool>,
    running: bool,
    /// What the run is doing, e.g. "Indexing"; `None` when no run is going.
    status: Option<String>,
    /// Classifying: files done and total.
    progress: Option<(usize, usize)>,
    ending: Option<Ending>,
    events: Option<Receiver<Event>>,
    /// Model, cost and latency for the status bar, for the whole app session.
    meter: Arc<SessionMeter>,
    /// The applies and exports of this session that ⌘Z can still undo, newest last.
    operations: Vec<i64>,
    /// What the last Apply, Export or Undo did, shown under the Plan card.
    file_note: Option<FileNote>,
    /// An Apply, Export or Undo is writing or deleting; only one at a time.
    file_busy: bool,
    /// GPUI cancels a task when it is dropped, so running tasks are kept here.
    _run: Task<()>,
    _ticker: Task<()>,
    _file_op: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// The lines under the Plan card after an Apply, Export or Undo.
struct FileNote {
    lines: Vec<String>,
    failed: bool,
}

impl EventEmitter<PanelEvent> for AgentPanel {}

impl AgentPanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let markdown = cx.new(|cx| TextViewState::markdown("", cx));
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Ask about your documents (⌘K)"));
        let owner_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Your name as on your documents"));
        let subscriptions = vec![
            cx.subscribe_in(&input, window, Self::on_input_event),
            cx.subscribe(&owner_input, |panel, _, event: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    panel.save_owner(cx);
                }
            }),
        ];

        let mut setup_error = None;
        let packs_folder = packs_dir(std::env::var(PACKS_DIR_ENV).ok().as_deref());
        let packs = match Packs::open(&packs_folder)
            .map_err(anyhow::Error::from)
            .and_then(|packs| list_packs(&packs))
        {
            Ok(packs) => packs,
            Err(err) => {
                setup_error = Some(format!("{err:#}"));
                Vec::new()
            }
        };
        let backend = Backend::from_env(
            std::env::var(REPLAY_ENV).ok().as_deref(),
            std::env::var(MOCK_SCRIPT_ENV).ok().as_deref(),
        )
        .unwrap_or_else(|err| {
            // Never fall back to live on a bad script: that would spend money.
            setup_error = Some(format!("{err:#}"));
            Backend::Replay(PathBuf::new())
        });

        Self {
            markdown,
            input,
            owner_input,
            pending_owner: None,
            scroll: ScrollHandle::new(),
            packs,
            setup_error,
            backend,
            #[cfg(test)]
            asks_before_mock: false,
            local_model: LocalModel::default(),
            consent: Arc::new(Consent::default()),
            transcript: Transcript::default(),
            history: Vec::new(),
            plan: None,
            asked: String::new(),
            stop: Arc::new(AtomicBool::new(false)),
            running: false,
            status: None,
            progress: None,
            ending: None,
            events: None,
            meter: Arc::new(SessionMeter::default()),
            operations: Vec::new(),
            file_note: None,
            file_busy: false,
            _run: Task::ready(()),
            _ticker: Task::ready(()),
            _file_op: Task::ready(()),
            _subscriptions: subscriptions,
        }
    }

    /// A folder's classify run has no ticker here, so the library's redraws show or hide
    /// the notice.
    pub fn redraw_notice(&self, cx: &mut Context<Self>) {
        cx.notify();
    }

    #[cfg(test)]
    pub fn consent(&self) -> &Arc<Consent> {
        &self.consent
    }

    /// An answer that cites these files.
    #[cfg(test)]
    pub fn answer_with_files(&mut self, files: &[PathBuf], cx: &mut Context<Self>) {
        let links = files.iter().map(|path| crate::pipeline::FileLink {
            id: String::new(),
            name: doc_packer_core::index::file_name(path),
            path: path.clone(),
        });
        self.ending = Some(Ending::Replied(Box::new(Reply {
            text: String::new(),
            card: None,
            links: links.collect(),
            undo: None,
            plan: None,
        })));
        cx.notify();
    }

    /// An answer with a plan for Apply.
    #[cfg(test)]
    pub fn answer_with_plan(&mut self, cx: &mut Context<Self>) {
        let reply = Reply {
            text: String::new(),
            card: Some(PlanCard {
                plan_id: 1,
                pack: self.packs[0].clone(),
                as_of: "2027-01-01".parse().unwrap(),
                items: Vec::new(),
                warning: None,
            }),
            links: Vec::new(),
            undo: None,
            plan: None,
        };
        self.pretend_run_end(crate::pipeline::RunEnd::Replied(Box::new(reply)), cx);
    }

    /// As if one question was asked and answered.
    #[cfg(test)]
    pub fn pretend_exchange(&mut self) {
        self.transcript.user("When does my passport expire?");
        self.history.push(ChatTurn {
            user: "When does my passport expire?".to_string(),
            assistant: "In 2030.".to_string(),
        });
    }

    #[cfg(test)]
    pub fn said(&self) -> &str {
        self.transcript.text()
    }

    #[cfg(test)]
    pub fn typed(&self, cx: &gpui_kit::App) -> String {
        self.input.read(cx).value().to_string()
    }

    /// Every model call is answered by `mock`, which also counts them. With `asks`, as live with
    /// the hosted model: the user must agree to sending first.
    #[cfg(test)]
    pub fn use_mock(&mut self, mock: &doc_packer_core::provider::MockProvider, asks: bool) {
        self.backend = Backend::Mock(mock.clone());
        self.asks_before_mock = asks;
    }

    #[cfg(test)]
    pub fn pretend_setup_error(&mut self) {
        self.setup_error = Some("The packs could not be read".to_string());
    }

    /// The next message would send something of this conversation.
    #[cfg(test)]
    pub fn remembers_something(&self) -> bool {
        !self.history.is_empty() || self.plan.is_some() || !self.transcript.text().is_empty()
    }

    /// A model call waits for the user's answer to the first-run notice.
    pub fn notice_waiting(&self) -> bool {
        self.consent.is_waiting()
    }

    /// The last run ended with an answer or an error, and New chat has not removed it.
    pub fn has_answer(&self) -> bool {
        matches!(self.ending, Some(Ending::Replied(_) | Ending::Failed(_)))
    }

    /// The packs or the backend could not be set up, which only the chat says.
    pub fn has_setup_error(&self) -> bool {
        self.setup_error.is_some()
    }

    /// This session's last apply or export that ⌘Z can still undo.
    pub fn last_apply(&self) -> Option<i64> {
        self.operations.last().copied()
    }

    /// A message, or an Apply, Export or Undo, is using the index database.
    pub fn is_busy(&self) -> bool {
        self.running || self.file_busy
    }

    /// For the status bar.
    pub fn meter_stats(&self) -> MeterStats {
        self.meter.stats()
    }

    /// Replies come from recordings or a script: what the footer says on hover, or `None`
    /// when live.
    pub fn offline_note(&self) -> Option<&'static str> {
        #[cfg(test)]
        if self.asks_before_mock {
            return None;
        }
        self.backend.offline_note()
    }

    fn card(&self) -> Option<&PlanCard> {
        match &self.ending {
            Some(Ending::Replied(reply)) => reply.card.as_ref(),
            _ => None,
        }
    }

    /// "New chat": forgets the conversation. The index, the saved plans and what ⌘Z can
    /// undo are kept.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        if self.running || self.file_busy {
            return;
        }
        self.markdown.update(cx, |md, cx| md.set_text("", cx));
        self.transcript = Transcript::default();
        self.history.clear();
        self.plan = None;
        self.ending = None;
        self.file_note = None;
        self.pending_owner = None;
        cx.notify();
    }

    /// The user chose another model; the root has checked that nothing runs. The conversation
    /// goes: one held with the model on this Mac must not reach the hosted one.
    pub fn model_changed(&mut self, model: ModelChoice, cx: &mut Context<Self>) {
        self.clear(cx);
        if model == ModelChoice::Hosted {
            self.local_model.stop();
        }
    }

    /// No owner name is set: shows the name prompt in the chat and keeps `message` to
    /// send once the name is saved.
    pub fn ask_owner(&mut self, message: Message, cx: &mut Context<Self>) {
        self.pending_owner = Some(message);
        cx.emit(PanelEvent::NeedsUser);
        cx.notify();
    }

    /// The prompt's Save (or Enter): a blank name does nothing.
    fn save_owner(&mut self, cx: &mut Context<Self>) {
        let Some(name) = owner_name(&self.owner_input.read(cx).value()) else {
            return;
        };
        let Some(asked) = self.pending_owner.take() else {
            return;
        };
        cx.emit(PanelEvent::OwnerNamed(name));
        if asked.is_typed() {
            self.send(cx);
        } else {
            cx.emit(PanelEvent::RunRequested(asked));
        }
        cx.notify();
    }

    /// Right-click, Add to Chat: the file names go after what is typed so far, and the
    /// user finishes the message ("check these for the visa pack") and sends it.
    pub fn add_files_to_input(
        &self,
        names: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = with_file_names(&self.input.read(cx).value(), names);
        self.input.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.focus(window, cx);
        });
    }

    /// Moves keyboard focus to the input box (bound to ⌘K).
    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Shows a short message, e.g. why a message cannot be sent yet. A reply on screen
    /// stays: the message is added to the conversation instead.
    pub fn show_message(&mut self, text: &str, cx: &mut Context<Self>) {
        self.show(Ending::Failed(text.to_string()), cx);
    }

    /// Like `show_message`, in the quiet grey of a notice: nothing went wrong, the user
    /// only has to wait or do something first.
    pub fn show_notice(&mut self, text: &str, cx: &mut Context<Self>) {
        self.show(Ending::Notice(text.to_string()), cx);
    }

    fn show(&mut self, ending: Ending, cx: &mut Context<Self>) {
        if matches!(self.ending, Some(Ending::Replied(_))) {
            let (Ending::Failed(text) | Ending::Notice(text)) = &ending else {
                return;
            };
            let note = self.transcript.note(&format!("*{text}*\n\n"));
            self.markdown.update(cx, |md, cx| md.push_str(&note, cx));
        } else {
            self.ending = Some(ending);
        }
        cx.emit(PanelEvent::NeedsUser);
        cx.notify();
    }

    fn on_input_event(
        &mut self,
        _input: &Entity<InputState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let InputEvent::PressEnter { secondary, .. } = event else {
            return;
        };
        // The text box takes ⌘↩ before the window's key binding sees it.
        if *secondary {
            return cx.emit(PanelEvent::ApplyRequested);
        }
        self.send(cx);
    }

    /// Sends what is typed as a new run (Enter or the send button); nothing while one runs.
    fn send(&mut self, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_string();
        if text.is_empty() || self.running {
            return;
        }
        cx.emit(PanelEvent::RunRequested(Message::typed(text)));
    }
}

/// The name typed in the prompt, trimmed; `None` if blank.
fn owner_name(typed: &str) -> Option<String> {
    let name = typed.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// `typed` with `names` after it, and a space so the user can type on straight away.
fn with_file_names(typed: &str, names: &[String]) -> String {
    let typed = typed.trim_end();
    let names = names.join(", ");
    if typed.is_empty() {
        format!("{names} ")
    } else {
        format!("{typed} {names} ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blank_name_is_not_saved() {
        assert_eq!(owner_name("   "), None);
        assert_eq!(owner_name("  Sam Sample "), Some("Sam Sample".to_string()));
    }

    #[test]
    fn added_files_go_after_what_is_typed() {
        let names = ["passport.pdf".to_string(), "lease.pdf".to_string()];
        assert_eq!(with_file_names("", &names), "passport.pdf, lease.pdf ");
        assert_eq!(
            with_file_names("check  ", &names[..1]),
            "check passport.pdf "
        );
    }
}
