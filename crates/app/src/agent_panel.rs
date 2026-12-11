//! The chat panel (spec §6): one conversation per session, each message run on a
//! background thread. The window root owns settings, so a message only asks it to run.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use aidm_core::agent::ChatTurn;
use aidm_core::packs::{Pack, Packs};
use aidm_core::provider::ProviderConfig;
use aidm_core::rules::OwnerProfile;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::text::TextViewState;
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, PathPromptOptions, ScrollHandle, Subscription,
    Task, Window,
};

use crate::apply_flow::{ApplyOutcome, UndoOutcome, apply_saved_plan, undo_operation};
use crate::backend::{
    AS_OF_ENV, Backend, KEYCHAIN_SERVICE_ENV, MOCK_SCRIPT_ENV, PACKS_DIR_ENV, REPLAY_ENV,
    list_packs, packs_dir, run_as_of,
};
use crate::chat::{Transcript, history_turn};
use crate::consent::Consent;
use crate::meter::{MeterStats, SessionMeter};
use crate::pipeline::{Event, Message, Reply, RunEnd, RunInput, run_message};
use crate::plan_card::PlanCard;

mod view;
use view::{failure_message, intro};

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
    /// Apply (⌘↩) or Undo: the root checks no index run is going. Undo of `None` is ⌘Z;
    /// `Some` is an undo the agent proposed and the user confirmed.
    ApplyRequested,
    UndoRequested(Option<i64>),
}

/// What the root hands over to start a run.
pub struct RunSettings {
    pub db_path: PathBuf,
    pub folders: Vec<PathBuf>,
    pub owner: OwnerProfile,
    /// The app data folder, where core's `provider.toml` lives.
    pub app_dir: PathBuf,
    /// The first-run notice was accepted before (stored in `app.toml`).
    pub notice_acknowledged: bool,
}

/// How the last message ended.
enum Ending {
    Replied(Reply),
    Stopped,
    Failed(String),
}

pub struct AgentPanel {
    /// The whole conversation as markdown.
    markdown: Entity<TextViewState>,
    input: Entity<InputState>,
    /// Keeps the newest text in view.
    scroll: ScrollHandle,
    packs: Vec<Pack>,
    /// Why the packs or the backend could not be set up; no message runs then.
    setup_error: Option<String>,
    backend: Backend,
    /// The answer to the first-run notice that documents are sent to the provider.
    consent: Arc<Consent>,
    transcript: Transcript,
    /// The exchanges so far, sent with each question so follow-ups work.
    history: Vec<ChatTurn>,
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
    /// The last apply of this session that ⌘Z can still act on.
    last_operation: Option<i64>,
    /// What the last Apply or Undo did, shown under the Plan card.
    file_note: Option<FileNote>,
    /// An Apply or Undo is copying or deleting; only one at a time.
    file_busy: bool,
    /// GPUI cancels a task when it is dropped, so running tasks are kept here.
    _run: Task<()>,
    _ticker: Task<()>,
    _file_op: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// The lines under the Plan card after an Apply or Undo.
struct FileNote {
    lines: Vec<String>,
    failed: bool,
}

impl EventEmitter<PanelEvent> for AgentPanel {}

impl AgentPanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let markdown = cx.new(|cx| TextViewState::markdown("", cx));
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Ask about your documents, or \"build my UK visa pack\" (⌘K)")
        });
        let subscriptions = vec![cx.subscribe_in(&input, window, Self::on_input_event)];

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
            scroll: ScrollHandle::new(),
            packs,
            setup_error,
            backend,
            consent: Arc::new(Consent::default()),
            transcript: Transcript::default(),
            history: Vec::new(),
            asked: String::new(),
            stop: Arc::new(AtomicBool::new(false)),
            running: false,
            status: None,
            progress: None,
            ending: None,
            events: None,
            meter: Arc::new(SessionMeter::default()),
            last_operation: None,
            file_note: None,
            file_busy: false,
            _run: Task::ready(()),
            _ticker: Task::ready(()),
            _file_op: Task::ready(()),
            _subscriptions: subscriptions,
        }
    }

    /// A message, or an Apply or Undo, is using the index database.
    pub fn is_busy(&self) -> bool {
        self.running || self.file_busy
    }

    /// For the status bar.
    pub fn meter_stats(&self) -> MeterStats {
        self.meter.stats()
    }

    /// Replies come from recordings or a script: the bar's cost was never spent.
    pub fn is_offline(&self) -> bool {
        self.backend.is_offline()
    }

    fn card(&self) -> Option<&PlanCard> {
        match &self.ending {
            Some(Ending::Replied(reply)) => reply.card.as_ref(),
            _ => None,
        }
    }

    /// ⌘↩: asks for a folder, then copies the Plan card's files into it on a background
    /// thread. The root has checked that no index run is going.
    pub fn apply(&mut self, db_path: PathBuf, cx: &mut Context<Self>) {
        if self.running || self.file_busy {
            return self.show_message("Wait for the current step to finish.", cx);
        }
        let Some(card) = self.card() else {
            return self.show_message("Nothing to apply yet: ask for a pack first.", cx);
        };
        let plan_id = card.plan_id;
        let pack = card.pack.clone();
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Copy here".into()),
        });
        self.file_busy = true;
        self._file_op = cx.spawn(async move |this, cx| {
            let target = match chosen.await {
                Ok(Ok(Some(mut paths))) if !paths.is_empty() => paths.swap_remove(0),
                Ok(Err(err)) => {
                    let message = format!("Cannot open the folder dialog: {err:#}");
                    let _ = this.update(cx, |panel, cx| {
                        panel.file_busy = false;
                        panel.show_message(&message, cx);
                    });
                    return;
                }
                // The user closed the dialog: nothing to do.
                _ => {
                    let _ = this.update(cx, |panel, cx| {
                        panel.file_busy = false;
                        cx.notify();
                    });
                    return;
                }
            };
            let outcome = cx
                .background_spawn(
                    async move { apply_saved_plan(&db_path, plan_id, &pack, &target) },
                )
                .await;
            let _ = this.update(cx, |panel, cx| panel.applied(outcome, cx));
        });
        cx.notify();
    }

    fn applied(&mut self, outcome: ApplyOutcome, cx: &mut Context<Self>) {
        self.file_busy = false;
        // A part-way apply has an id too: Undo removes what it copied.
        if outcome.operation_id.is_some() {
            self.last_operation = outcome.operation_id;
        }
        self.file_note = Some(FileNote {
            lines: outcome.lines,
            failed: outcome.failed,
        });
        self.scroll.scroll_to_bottom();
        cx.notify();
    }

    /// Removes the copies of apply `operation`, where they are unchanged: ⌘Z passes
    /// `None` for this session's last apply; a confirmed agent proposal passes its id.
    pub fn undo(&mut self, db_path: PathBuf, operation: Option<i64>, cx: &mut Context<Self>) {
        if self.running || self.file_busy {
            return self.show_message("Wait for the current step to finish.", cx);
        }
        let Some(operation_id) = operation.or(self.last_operation) else {
            self.file_note = Some(FileNote {
                lines: vec!["Nothing to undo: no apply in this session.".to_string()],
                failed: false,
            });
            cx.notify();
            return;
        };
        // The offer is answered: it goes, whatever the undo finds. ⌘Z leaves it alone.
        if operation.is_some()
            && let Some(Ending::Replied(reply)) = &mut self.ending
        {
            reply.undo = None;
        }
        self.file_busy = true;
        let work = cx.background_spawn(async move { undo_operation(&db_path, operation_id) });
        self._file_op = cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |panel, cx| panel.undone(operation_id, result, cx));
        });
        cx.notify();
    }

    fn undone(
        &mut self,
        operation_id: i64,
        result: anyhow::Result<UndoOutcome>,
        cx: &mut Context<Self>,
    ) {
        self.file_busy = false;
        self.file_note = Some(match result {
            Ok(outcome) => {
                // Kept files that only failed to delete can be retried with Undo again;
                // the other kept files stay kept on every try.
                if !outcome.retry_possible && self.last_operation == Some(operation_id) {
                    self.last_operation = None;
                }
                FileNote {
                    lines: outcome.lines,
                    failed: false,
                }
            }
            Err(err) => FileNote {
                lines: vec![format!("Undo failed: {err:#}")],
                failed: true,
            },
        });
        self.scroll.scroll_to_bottom();
        cx.notify();
    }

    /// "New chat": forgets the conversation. The index, the saved plans and ⌘Z's last
    /// apply are kept.
    fn clear(&mut self, cx: &mut Context<Self>) {
        if self.running || self.file_busy {
            return;
        }
        self.markdown.update(cx, |md, cx| md.set_text("", cx));
        self.transcript = Transcript::default();
        self.history.clear();
        self.ending = None;
        self.file_note = None;
        cx.notify();
    }

    /// Moves keyboard focus to the input box (bound to ⌘K).
    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Shows a short message, e.g. why a message cannot be sent yet. A reply on screen
    /// stays: the message is added to the conversation instead.
    pub fn show_message(&mut self, text: &str, cx: &mut Context<Self>) {
        if matches!(self.ending, Some(Ending::Replied(_))) {
            let note = self.transcript.note(&format!("*{text}*\n\n"));
            self.markdown.update(cx, |md, cx| md.push_str(&note, cx));
        } else {
            self.ending = Some(Ending::Failed(text.to_string()));
        }
        cx.notify();
    }

    fn on_input_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let InputEvent::PressEnter { secondary, .. } = event else {
            return;
        };
        // The text box takes ⌘↩ before the window's key binding sees it.
        if *secondary {
            cx.emit(PanelEvent::ApplyRequested);
            return;
        }
        let text = input.read(cx).value().trim().to_string();
        if text.is_empty() || self.running {
            return;
        }
        input.update(cx, |input, cx| input.set_value("", window, cx));
        cx.emit(PanelEvent::RunRequested(Message::typed(text)));
    }

    /// Sends `message` to the agent. The root has checked that there are folders and an
    /// owner.
    pub fn start(&mut self, message: Message, settings: RunSettings, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        // One writer at a time: Apply and Undo use the same database as the run.
        if self.file_busy {
            return self.show_message("Wait for Apply or Undo to finish.", cx);
        }
        if let Some(err) = &self.setup_error {
            let err = err.clone();
            return self.show_message(&err, cx);
        }
        let config = match ProviderConfig::load(&ProviderConfig::path_in(&settings.app_dir)) {
            Ok(config) => config,
            Err(err) => return self.show_message(&format!("{err:#}"), cx),
        };
        let Some(cache_dir) = dirs::cache_dir().map(|dir| dir.join(crate::settings::APP_DIR_NAME))
        else {
            return self.show_message("Cannot find the app cache folder.", cx);
        };
        // The one place a run reads the clock; rules only ever get this date.
        let today = chrono::Local::now().date_naive();
        let as_of = run_as_of(
            &self.backend,
            std::env::var(AS_OF_ENV).ok().as_deref(),
            today,
        );

        let mut added = String::new();
        if self.transcript.text().is_empty() {
            added.push_str(&self.transcript.note(&intro(&self.backend, as_of)));
        }
        added.push_str(&self.transcript.user(&message.text));
        self.markdown.update(cx, |md, cx| md.push_str(&added, cx));
        self.scroll.scroll_to_bottom();

        let request = message.request();
        self.asked = message.text;
        let input = RunInput {
            db_path: settings.db_path,
            folders: settings.folders,
            request,
            history: self.history.clone(),
            packs_dir: packs_dir(std::env::var(PACKS_DIR_ENV).ok().as_deref()),
            owner: settings.owner,
            as_of,
            cache_dir,
            config,
            meter: self.meter.clone(),
        };
        // The notice is about live sends: offline nothing is sent, and an accepted notice
        // is stored, so neither asks.
        if self.backend.is_offline() || settings.notice_acknowledged {
            self.consent = Arc::new(Consent::allowed());
        } else {
            self.consent.start_run();
        }
        self.stop = Arc::new(AtomicBool::new(false));
        self.running = true;
        self.status = Some("Starting".to_string());
        self.progress = None;
        self.ending = None;
        // The old card goes, so its Apply note goes too. Undo of that apply stays on ⌘Z.
        self.file_note = None;

        let (tx, rx) = mpsc::channel();
        self.events = Some(rx);
        let backend = self.backend.clone();
        let consent = self.consent.clone();
        let stop = self.stop.clone();
        let work = cx.background_spawn(async move {
            // Built here, not on the UI thread: a live key read may show a Keychain dialog.
            let keychain_service = std::env::var(KEYCHAIN_SERVICE_ENV).ok();
            let provider = backend.provider(&input.config, keychain_service.as_deref())?;
            run_message(&input, &provider, &consent, &stop, &tx)
        });
        self._run = cx.spawn(async move |this, cx| {
            let result = work.await;
            // `Err` means the window was closed; nothing left to update.
            let _ = this.update(cx, |panel, cx| panel.finish(result, cx));
        });
        self._ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(EVENT_TICK).await;
                let running = this.update(cx, |panel, cx| {
                    panel.drain_events(cx);
                    panel.running
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
            }
        });
        cx.notify();
    }

    fn drain_events(&mut self, cx: &mut Context<Self>) {
        let Some(events) = &self.events else { return };
        let mut text = String::new();
        for event in events.try_iter() {
            if let Some(more) = self.transcript.apply(&event) {
                text.push_str(&more);
            }
            match event {
                Event::Status(status) => {
                    self.status = Some(status);
                    self.progress = None;
                }
                Event::Progress { done, total } => {
                    self.status = Some("Classifying".to_string());
                    self.progress = Some((done, total));
                }
                Event::Note(_) | Event::Text(_) | Event::Tool(_) => {}
            }
        }
        if !text.is_empty() {
            self.markdown.update(cx, |md, cx| md.push_str(&text, cx));
            self.scroll.scroll_to_bottom();
        }
        // Also redraws the notice when a model call starts waiting for it.
        cx.notify();
    }

    fn finish(&mut self, result: anyhow::Result<RunEnd>, cx: &mut Context<Self>) {
        // Events sent just before the end are still queued.
        self.drain_events(cx);
        self.events = None;
        self.running = false;
        self.status = None;
        self.progress = None;
        self.ending = Some(match result {
            Ok(RunEnd::Replied(reply)) => {
                let reply = *reply;
                self.transcript.end_reply();
                self.markdown.update(cx, |md, cx| md.push_str("\n\n", cx));
                self.history.push(history_turn(&self.asked, &reply));
                Ending::Replied(reply)
            }
            Ok(RunEnd::Stopped) => {
                self.take_back_reply(cx);
                Ending::Stopped
            }
            Err(err) => {
                self.take_back_reply(cx);
                Ending::Failed(failure_message(&self.backend, &format!("{err:#}")))
            }
        });
        self.scroll.scroll_to_bottom();
        cx.emit(PanelEvent::RunFinished);
        cx.notify();
    }

    /// Half a plan reads like a plan: with no reply, take the agent's text back.
    fn take_back_reply(&mut self, cx: &mut Context<Self>) {
        if self.transcript.end_without_reply() {
            let text = self.transcript.text().to_string();
            self.markdown.update(cx, |md, cx| md.set_text(&text, cx));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_replay_miss_explains_why_the_run_stopped() {
        let replay = Backend::Replay(PathBuf::from("evals/cassettes/v1"));
        let error = "replay has no cassette for an agent call";
        assert!(failure_message(&replay, error).contains("stops there"));
        assert_eq!(failure_message(&Backend::Live, error), error);
    }

    #[test]
    fn a_new_conversation_says_its_date_and_mode() {
        let as_of = "2026-12-10".parse().unwrap();
        assert_eq!(intro(&Backend::Live, as_of), "*As of 2026-12-10.*\n\n");
        let replay = intro(&Backend::Replay(PathBuf::from("cassettes")), as_of);
        assert!(replay.contains("nothing is sent"), "{replay}");
    }
}
