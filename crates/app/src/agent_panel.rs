//! The agent panel (spec §6): pick a pack, watch the steps (indexing → classifying →
//! planning → verifying) and the planner's streamed text, then read the Plan card.
//! Default gpui-component styling only; no design work yet.
//!
//! The run itself is `pipeline::run_pipeline` on a background thread. The panel drains
//! its events on a timer, shows the image notice when a vision call is waiting for the
//! user, and draws the card at the end. The window root (`main.rs`) owns the settings and
//! the file list, so a pack button only asks it to start a run ([`PanelEvent`]).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use aidm_core::packs::Pack;
use aidm_core::provider::ProviderConfig;
use aidm_core::rules::OwnerProfile;
use aidm_core::verify::ItemStatus;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, PathPromptOptions, Render, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
};

use crate::apply_flow::{ApplyOutcome, UndoOutcome, apply_saved_plan, undo_operation};
use crate::pipeline::{
    AS_OF_ENV, Backend, Consent, Event, KEYCHAIN_SERVICE_ENV, MeterStats, PACKS_DIR_ENV, PlanCard,
    REPLAY_ENV, RunEnd, RunInput, SessionMeter, Stage, StepMark, Transcript, list_packs,
    pack_for_prompt, packs_dir, run_as_of, run_pipeline, step_marks,
};

/// The first-run notice's wording, from spec §11.
const PROVIDER_NOTICE: &str =
    "Sent to Nebius (processing location may vary; not retained when zero data retention is on)";

/// How often the panel takes new events from a running pipeline.
const EVENT_TICK: Duration = Duration::from_millis(50);

/// Asks the window root to do something only it can.
pub enum PanelEvent {
    /// The user picked a pack: the root checks the settings, then calls `start`.
    RunRequested(String),
    /// A run ended; classifications may have changed, so the file list should reload.
    RunFinished,
    /// The user accepted the first-run notice: the root stores it so it never shows again.
    NoticeAcknowledged,
    /// Apply (⌘↩) or Undo (⌘Z) was asked for: the root checks no index run is going,
    /// then calls `apply` or `undo` with the database path.
    ApplyRequested,
    UndoRequested,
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

/// How the last run ended.
enum Ending {
    Planned(PlanCard),
    Stopped,
    Failed(String),
}

pub struct AgentPanel {
    /// The streamed text: notes and the planner's own words.
    markdown: Entity<TextViewState>,
    input: Entity<InputState>,
    /// Keeps the newest text in view.
    scroll: ScrollHandle,
    packs: Vec<Pack>,
    /// Why the packs could not be read, if they could not.
    packs_error: Option<String>,
    backend: Backend,
    /// The answer to the first-run notice that documents are sent to the provider.
    consent: Arc<Consent>,
    /// The text shown, kept so a failed plan turn's partial text can be taken back.
    transcript: Transcript,
    /// The Stop button of the current run.
    stop: Arc<AtomicBool>,
    running: bool,
    /// The step the run is on; `None` before the first run.
    stage: Option<Stage>,
    /// Classifying: files done and total.
    progress: Option<(usize, usize)>,
    ending: Option<Ending>,
    events: Option<Receiver<Event>>,
    /// Model, cost and latency for the status bar, for the whole app session.
    meter: Arc<SessionMeter>,
    /// The last apply of this session that Undo can still act on.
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
                .placeholder("Name a pack, e.g. \"build my UK visa pack\" (⌘K)")
        });
        let subscriptions = vec![cx.subscribe_in(&input, window, Self::on_input_event)];

        let (packs, packs_error) =
            match list_packs(&packs_dir(std::env::var(PACKS_DIR_ENV).ok().as_deref())) {
                Ok(packs) => (packs, None),
                Err(err) => (Vec::new(), Some(format!("{err:#}"))),
            };

        Self {
            markdown,
            input,
            scroll: ScrollHandle::new(),
            packs,
            packs_error,
            backend: Backend::from_env(std::env::var(REPLAY_ENV).ok().as_deref()),
            consent: Arc::new(Consent::default()),
            transcript: Transcript::default(),
            stop: Arc::new(AtomicBool::new(false)),
            running: false,
            stage: None,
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

    /// A pack run, or an Apply or Undo, is using the index database.
    pub fn is_busy(&self) -> bool {
        self.running || self.file_busy
    }

    /// For the status bar.
    pub fn meter_stats(&self) -> MeterStats {
        self.meter.stats()
    }

    /// Replies come from recordings: the bar's cost was never spent.
    pub fn is_replay(&self) -> bool {
        matches!(self.backend, Backend::Replay(_))
    }

    /// ⌘↩: asks for a folder, then copies the Plan card's files into it on a background
    /// thread. The root has checked that no index run is going.
    pub fn apply(&mut self, db_path: PathBuf, cx: &mut Context<Self>) {
        if self.running || self.file_busy {
            return self.show_message("Wait for the current step to finish.", cx);
        }
        let Some(Ending::Planned(card)) = &self.ending else {
            return self.show_message("Nothing to apply yet: run a pack first.", cx);
        };
        let plan_id = card.plan_id;
        let Some(pack) = self.packs.iter().find(|p| p.id == card.pack_id).cloned() else {
            return self.show_message(&format!("Unknown pack `{}`.", card.pack_id), cx);
        };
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

    /// ⌘Z: removes the copies of this session's last apply, where they are unchanged.
    pub fn undo(&mut self, db_path: PathBuf, cx: &mut Context<Self>) {
        if self.running || self.file_busy {
            return self.show_message("Wait for the current step to finish.", cx);
        }
        let Some(operation_id) = self.last_operation else {
            self.file_note = Some(FileNote {
                lines: vec!["Nothing to undo: no apply in this session.".to_string()],
                failed: false,
            });
            cx.notify();
            return;
        };
        self.file_busy = true;
        let work = cx.background_spawn(async move { undo_operation(&db_path, operation_id) });
        self._file_op = cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |panel, cx| panel.undone(result, cx));
        });
        cx.notify();
    }

    fn undone(&mut self, result: anyhow::Result<UndoOutcome>, cx: &mut Context<Self>) {
        self.file_busy = false;
        self.file_note = Some(match result {
            Ok(outcome) => {
                // Kept files that only failed to delete can be retried with Undo again;
                // the other kept files stay kept on every try.
                if !outcome.retry_possible {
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

    /// "New run": empties the panel after a run ended, so the error or old card no longer
    /// holds the screen. The index, the saved plans and ⌘Z's last apply are kept.
    fn clear(&mut self, cx: &mut Context<Self>) {
        if self.running || self.file_busy {
            return;
        }
        self.markdown.update(cx, |md, cx| md.set_text("", cx));
        self.transcript = Transcript::default();
        self.stage = None;
        self.progress = None;
        self.ending = None;
        self.file_note = None;
        cx.notify();
    }

    /// Moves keyboard focus to the input box (bound to ⌘K).
    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Shows a short message in place of a run's result, e.g. why a run cannot start.
    /// A Plan card on screen stays: the message is added to the text above it instead.
    pub fn show_message(&mut self, text: &str, cx: &mut Context<Self>) {
        if matches!(self.ending, Some(Ending::Planned(_))) {
            let note = format!("\n\n*{text}*\n\n");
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
        let prompt = input.read(cx).value().trim().to_string();
        if prompt.is_empty() || self.running {
            return;
        }
        input.update(cx, |input, cx| input.set_value("", window, cx));
        match pack_for_prompt(&prompt, &self.packs) {
            Some(pack) => cx.emit(PanelEvent::RunRequested(pack.id.clone())),
            None => self.show_message(
                "Name one pack (for example \"UK visa\" or \"rental\"), or pick one above. \
                 Other questions are not answered yet.",
                cx,
            ),
        }
    }

    /// Starts a run of `pack_id`. The root has checked that there are folders and an owner.
    pub fn start(&mut self, pack_id: &str, settings: RunSettings, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        // One writer at a time: Apply and Undo use the same database as the run.
        if self.file_busy {
            return self.show_message("Wait for Apply or Undo to finish.", cx);
        }
        let Some(pack) = self.packs.iter().find(|p| p.id == pack_id).cloned() else {
            return self.show_message(&format!("Unknown pack `{pack_id}`."), cx);
        };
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

        let mut intro = format!("### {}\n\nAs of {as_of}.", pack.name);
        if let Backend::Replay(dir) = &self.backend {
            intro.push_str(&format!(
                " Replay mode: answers come from the recordings in `{}`; nothing is sent.",
                dir.display()
            ));
        }
        intro.push_str("\n\n");
        self.markdown.update(cx, |md, cx| md.set_text(&intro, cx));
        self.transcript = Transcript::new(&intro);

        let input = RunInput {
            db_path: settings.db_path,
            folders: settings.folders,
            pack,
            owner: settings.owner,
            as_of,
            cache_dir,
            config,
            meter: self.meter.clone(),
        };
        // The notice is about live sends: a replay sends nothing, and an accepted notice
        // is stored, so neither asks.
        if matches!(self.backend, Backend::Replay(_)) || settings.notice_acknowledged {
            self.consent = Arc::new(Consent::allowed());
        } else {
            self.consent.start_run();
        }
        self.stop = Arc::new(AtomicBool::new(false));
        self.running = true;
        self.stage = None;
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
            run_pipeline(&input, provider.as_ref(), &consent, &stop, &tx)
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
                text.push_str(more);
            }
            match event {
                Event::Stage(stage) => {
                    self.stage = Some(stage);
                    self.progress = None;
                }
                Event::Progress { done, total } => self.progress = Some((done, total)),
                Event::Text(_) => {}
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
        // Half a plan reads like a plan: with none made, take the planner's text back.
        let planned = matches!(result, Ok(RunEnd::Planned(_)));
        if !planned && self.transcript.end_without_plan() {
            let text = self.transcript.text().to_string();
            self.markdown.update(cx, |md, cx| md.set_text(&text, cx));
        }
        self.ending = Some(match result {
            Ok(RunEnd::Planned(card)) => Ending::Planned(card),
            Ok(RunEnd::Stopped) => Ending::Stopped,
            Err(err) => Ending::Failed(failure_message(&self.backend, &format!("{err:#}"))),
        });
        self.scroll.scroll_to_bottom();
        cx.emit(PanelEvent::RunFinished);
        cx.notify();
    }

    fn render_packs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut row = h_flex().gap_2().flex_wrap();
        for (ix, pack) in self.packs.iter().enumerate() {
            let id = pack.id.clone();
            row = row.child(
                Button::new(("pack", ix))
                    .label(pack.name.clone())
                    .disabled(self.is_busy())
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(PanelEvent::RunRequested(id.clone()))
                    })),
            );
        }
        if self.running {
            let stop = self.stop.clone();
            row = row.child(Button::new("stop-run").label("Stop").on_click(cx.listener(
                move |_, _, _, cx| {
                    stop.store(true, Ordering::Relaxed);
                    cx.notify();
                },
            )));
        }
        if shows_new_run(self.running, self.stage.is_some() || self.ending.is_some()) {
            row = row.child(
                Button::new("new-run")
                    .label("New run")
                    .disabled(self.file_busy)
                    .on_click(cx.listener(|panel, _, _, cx| panel.clear(cx))),
            );
        }
        if let Some(err) = &self.packs_error {
            // `w_full`, so a long error wraps in the row instead of running off the panel.
            row = row.child(
                div()
                    .w_full()
                    .text_color(cx.theme().danger)
                    .child(err.clone()),
            );
        }
        row
    }

    /// `✓ Indexing  ● Classifying 3/12  ○ Planning  ○ Verifying`.
    fn render_steps(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let stage = self.stage?;
        let finished = !self.running && matches!(self.ending, Some(Ending::Planned(_)));
        let mut row = h_flex().gap_3().text_sm();
        for (step, mark) in step_marks(stage, finished) {
            let mut text = format!("{} {}", mark.symbol(), step.label());
            if mark == StepMark::Active
                && step == Stage::Classifying
                && let Some((done, total)) = self.progress
            {
                text.push_str(&format!(" {done}/{total}"));
            }
            let color = match mark {
                StepMark::Pending => cx.theme().muted_foreground,
                StepMark::Active | StepMark::Done => cx.theme().foreground,
            };
            row = row.child(div().text_color(color).child(text));
        }
        Some(row)
    }

    /// The first-run notice (spec §11), shown once, before the first live send. Until
    /// it is answered, the waiting model call sends nothing.
    fn render_notice(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if !self.running || !self.consent.is_waiting() {
            return None;
        }
        let allow = self.consent.clone();
        let refuse = self.consent.clone();
        let stop = self.stop.clone();
        Some(
            v_flex()
                .gap_2()
                .p_2()
                .border_1()
                .border_color(cx.theme().warning)
                .rounded_md()
                .child(
                    "To read your documents, their text, and images of photos and scanned \
                     pages, are sent to the model provider.",
                )
                .child(PROVIDER_NOTICE)
                .child(
                    h_flex()
                        .gap_2()
                        .child(Button::new("notice-send").primary().label("Send").on_click(
                            cx.listener(move |_, _, _, cx| {
                                allow.answer(true);
                                cx.emit(PanelEvent::NoticeAcknowledged);
                                cx.notify();
                            }),
                        ))
                        .child(Button::new("notice-refuse").label("Don't send").on_click(
                            cx.listener(move |_, _, _, cx| {
                                // Nothing may go out this run, so the run stops; the
                                // notice shows again next time.
                                refuse.answer(false);
                                stop.store(true, Ordering::Relaxed);
                                cx.notify();
                            }),
                        )),
                ),
        )
    }

    /// Apply and Undo under the Plan card.
    fn render_file_actions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.running || self.file_busy;
        let buttons = h_flex()
            .gap_2()
            .child(
                Button::new("apply-plan")
                    .primary()
                    .label("Apply… (⌘↩)")
                    .disabled(busy)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PanelEvent::ApplyRequested))),
            )
            .child(
                Button::new("undo-apply")
                    .label("Undo (⌘Z)")
                    .disabled(busy || self.last_operation.is_none())
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PanelEvent::UndoRequested))),
            );
        let mut column = v_flex().gap_1().child(buttons);
        if self.file_busy {
            column = column.child(div().text_sm().child("Working…"));
        }
        column
    }

    /// What the last Apply or Undo did. Shown with or without a Plan card, since ⌘Z
    /// works after a later run too.
    fn render_file_note(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let note = self.file_note.as_ref()?;
        let color = if note.failed {
            cx.theme().danger
        } else {
            cx.theme().foreground
        };
        let mut column = v_flex().gap_1().pt_1();
        for line in &note.lines {
            column = column.child(div().text_sm().text_color(color).child(line.clone()));
        }
        Some(column)
    }

    fn render_ending(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let element = match self.ending.as_ref()? {
            Ending::Planned(card) => v_flex()
                .gap_2()
                .child(render_card(card, cx))
                .child(self.render_file_actions(cx))
                .into_any_element(),
            Ending::Stopped => div()
                .text_color(cx.theme().muted_foreground)
                .child("Stopped. Documents classified so far are kept.")
                .into_any_element(),
            // A width to wrap at: without it the line takes its own length and runs off
            // the panel.
            Ending::Failed(message) => div()
                .w_full()
                .text_color(cx.theme().danger)
                .child(message.clone())
                .into_any_element(),
        };
        Some(element)
    }
}

/// The Plan card: per requirement its status, chosen files, the model's reason and any
/// check that did not pass.
fn render_card(card: &PlanCard, cx: &mut Context<AgentPanel>) -> impl IntoElement {
    let theme = cx.theme();
    let mut list = v_flex()
        .gap_3()
        .p_3()
        .border_1()
        .border_color(theme.border)
        .rounded_md()
        .child(div().text_lg().child(format!("Plan: {}", card.pack_name)));
    for item in &card.items {
        let status_color = match item.status {
            ItemStatus::Ok => theme.success,
            ItemStatus::Problem => theme.warning,
            ItemStatus::Missing => theme.danger,
        };
        let files = if item.files.is_empty() {
            "no file".to_string()
        } else {
            item.files.join(", ")
        };
        let mut row = v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .w_16()
                            .text_color(status_color)
                            .child(item.status.as_str()),
                    )
                    .child(div().flex_1().child(item.label.clone())),
            )
            .child(div().pl_16().text_sm().child(files));
        if let Some(rationale) = &item.rationale {
            row = row.child(
                div()
                    .pl_16()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(rationale.clone()),
            );
        }
        for warning in &item.warnings {
            row = row.child(
                div()
                    .pl_16()
                    .text_sm()
                    .text_color(status_color)
                    .child(format!("⚠ {warning}")),
            );
        }
        list = list.child(row);
    }
    list
}

/// "New run" shows once a run has left something on the panel, and not while one runs
/// (Stop is there then).
fn shows_new_run(running: bool, panel_has_run: bool) -> bool {
    !running && panel_has_run
}

/// The error line, with a hint where the next step is not obvious.
fn failure_message(backend: &Backend, error: &str) -> String {
    if matches!(backend, Backend::Replay(_)) && error.contains("replay has no cassette for a plan")
    {
        return format!(
            "{error}. Replay has no recorded plan reply for this pack, owner, date and set \
             of documents, so the run stops at planning."
        );
    }
    error.to_string()
}

impl Render for AgentPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // `w_full`, so the text and the error line wrap at the panel's width.
        let mut body = v_flex()
            .w_full()
            .gap_2()
            .child(TextView::new(&self.markdown));
        if let Some(ending) = self.render_ending(cx) {
            body = body.child(ending);
        }
        body = body.children(self.render_file_note(cx));
        v_flex()
            .size_full()
            .p_4()
            .gap_2()
            .child(self.render_packs(cx))
            .children(self.render_steps(cx))
            .children(self.render_notice(cx))
            .child(
                div()
                    .id("agent-body")
                    .flex_1()
                    .w_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(body),
            )
            .child(Input::new(&self.input))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_replay_miss_explains_why_the_run_stopped() {
        let replay = Backend::Replay(PathBuf::from("evals/cassettes/v1"));
        let error = "no plan: replay has no cassette for a plan call";
        assert!(failure_message(&replay, error).contains("stops at planning"));
        assert_eq!(failure_message(&Backend::Live, error), error);
    }

    #[test]
    fn new_run_shows_after_a_run_and_never_during_one() {
        assert!(shows_new_run(false, true));
        assert!(!shows_new_run(true, true));
        // A fresh panel has nothing to clear.
        assert!(!shows_new_run(false, false));
    }
}
