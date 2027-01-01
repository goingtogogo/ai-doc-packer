//! Running one chat message: start it on a background thread, stream its events into the
//! transcript, and keep its reply.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use doc_packer_core::provider::ProviderConfig;
use gpui_kit::{AppContext as _, Context, Window};

use crate::agent_panel::{AgentPanel, EVENT_TICK, Ending, PanelEvent, RunSettings};
use crate::backend::{
    AS_OF_ENV, Backend, KEYCHAIN_SERVICE_ENV, PACKS_DIR_ENV, packs_dir, run_as_of,
};
use crate::chat::history_turn;
use crate::classify_step::ClassifySetup;
use crate::indexer::{ClassifyRun, FilesToLabel};
use crate::pipeline::{Event, Message, RunEnd, RunInput, run_message};
use crate::settings::ModelChoice;

impl AgentPanel {
    /// Sends `message` to the agent. The root has checked that there are folders and an
    /// owner.
    pub fn start(
        &mut self,
        message: Message,
        settings: RunSettings,
        files: FilesToLabel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.running {
            return;
        }
        self.pending_owner = None;
        // One writer at a time: Apply and Undo use the same database as the run.
        if self.file_busy {
            return self.show_notice(
                "Apply, Export or Undo is still running. Please send it again in a moment.",
                cx,
            );
        }
        if let Some(err) = &self.setup_error {
            let err = err.clone();
            return self.show_message(&err, cx);
        }
        let classify = match self.classify_setup(&settings.app_dir, settings.model) {
            Ok(classify) => classify,
            Err(err) => return self.show_message(&err, cx),
        };
        // Typed text leaves the box only now, so a message that can't start yet is kept.
        if message.is_typed() {
            self.input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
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
            plan: self.plan.clone(),
            packs_dir: packs_dir(std::env::var(PACKS_DIR_ENV).ok().as_deref()),
            owner: settings.owner,
            as_of,
            classify,
            files,
        };
        self.prepare_consent(settings.notice_acknowledged);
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
            let service = keychain_service.as_deref();
            let provider = match input.classify.provider(&backend, service, &stop) {
                // Stop while the model on this Mac was starting.
                Err(_) if stop.load(Ordering::Relaxed) => return Ok(RunEnd::Stopped),
                provider => provider?,
            };
            run_message(&input, &provider, &consent, &stop, &tx)
        });
        self._run = cx.spawn(async move |this, cx| {
            let result = work.await;
            // `Err` means the window was closed; nothing left to update.
            let _ = this.update(cx, |panel, cx| panel.finish(result, cx));
        });
        self.start_ticker(cx);
        cx.notify();
    }

    fn start_ticker(&mut self, cx: &mut Context<Self>) {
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
    }

    /// As if a run had just started; what is sent here is its answer.
    #[cfg(test)]
    pub fn pretend_run(&mut self, cx: &mut Context<Self>) -> mpsc::Sender<Event> {
        let (answer, events) = mpsc::channel();
        self.events = Some(events);
        self.running = true;
        self.start_ticker(cx);
        answer
    }

    /// What classifying after a folder is added needs: this panel's backend, notice and
    /// meter, so that run asks and counts like a message does.
    pub fn classify_run(
        &mut self,
        app_dir: &Path,
        model: ModelChoice,
        notice_acknowledged: bool,
        files: FilesToLabel,
    ) -> Result<ClassifyRun, String> {
        if let Some(err) = &self.setup_error {
            return Err(err.clone());
        }
        let setup = self.classify_setup(app_dir, model)?;
        self.prepare_consent(notice_acknowledged);
        Ok(ClassifyRun {
            backend: self.backend.clone(),
            consent: self.consent.clone(),
            setup,
            keychain_service: std::env::var(KEYCHAIN_SERVICE_ENV).ok(),
            files,
        })
    }

    /// The one place that turns the user's choice into a model, for the chat and for labelling.
    fn classify_setup(&self, app_dir: &Path, model: ModelChoice) -> Result<ClassifySetup, String> {
        // Recorded and scripted answers were made for the hosted model.
        let on_this_mac = model == ModelChoice::ThisMac && !self.backend.is_offline();
        let config = if on_this_mac {
            ProviderConfig::local()
        } else {
            ProviderConfig::load(&ProviderConfig::path_in(app_dir))
                .map_err(|err| format!("{err:#}"))?
        };
        let cache_dir = dirs::cache_dir()
            .map(|dir| dir.join(doc_packer_core::app_dir::APP_DIR_NAME))
            .ok_or("Cannot find the app cache folder.")?;
        Ok(ClassifySetup {
            cache_dir,
            config,
            local_model: on_this_mac.then(|| self.local_model.clone()),
            meter: self.meter.clone(),
        })
    }

    /// The notice is about live sends: offline nothing is sent, and an accepted notice is
    /// stored, so neither asks. The same `Consent` is kept, as a folder run may hold it.
    fn prepare_consent(&self, notice_acknowledged: bool) {
        if self.offline_note().is_some() || notice_acknowledged {
            self.consent.answer(true);
        } else {
            self.consent.start_run();
        }
    }

    fn drain_events(&mut self, cx: &mut Context<Self>) {
        let Some(events) = &self.events else { return };
        let mut text = String::new();
        let mut taken_back = false;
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
                Event::TakeBack => taken_back = true,
                Event::Note(_) | Event::Text(_) | Event::Tool(_) | Event::FileNames(_) => {}
            }
        }
        if taken_back {
            self.show_transcript(cx);
        } else if !text.is_empty() {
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
                self.transcript.end_reply(&reply.text);
                self.show_transcript(cx);
                self.history.push(history_turn(&self.asked, &reply));
                if reply.plan.is_some() {
                    self.plan = reply.plan.clone();
                }
                Ending::Replied(reply)
            }
            Ok(RunEnd::Stopped) => {
                self.take_back_reply(cx);
                Ending::Stopped
            }
            Err(err) => {
                self.take_back_reply(cx);
                cx.emit(PanelEvent::NeedsUser);
                Ending::Failed(failure_message(&self.backend, &format!("{err:#}")))
            }
        });
        self.scroll.scroll_to_bottom();
        cx.emit(PanelEvent::RunFinished);
        cx.notify();
    }

    #[cfg(test)]
    pub fn pretend_run_end(&mut self, end: RunEnd, cx: &mut Context<Self>) {
        self.finish(Ok(end), cx);
    }

    /// As if a run had just ended with an error.
    #[cfg(test)]
    pub fn pretend_failed_run(&mut self, cx: &mut Context<Self>) {
        self.finish(Err(anyhow::anyhow!("no answer")), cx);
    }

    /// Half a plan reads like a plan: with no reply, take the agent's text back.
    fn take_back_reply(&mut self, cx: &mut Context<Self>) {
        if self.transcript.end_without_reply() {
            self.show_transcript(cx);
        }
    }

    /// Draws the whole conversation again, for a change to text already shown.
    fn show_transcript(&mut self, cx: &mut Context<Self>) {
        let text = self.transcript.text().to_string();
        self.markdown.update(cx, |md, cx| md.set_text(&text, cx));
    }
}

/// The note at the top of a new conversation.
fn intro(backend: &Backend, as_of: chrono::NaiveDate) -> String {
    let mode = match backend {
        Backend::Live => String::new(),
        Backend::Replay(dir) => format!(
            " Replay mode: answers come from the recordings in `{}`; nothing is sent.",
            dir.display()
        ),
        // Mock mode is for demos and screenshots; the footer's "offline" note says it.
        Backend::Mock(_) => String::new(),
    };
    format!("*As of {}.{mode}*\n\n", crate::rows::date_label(as_of))
}

/// The error line, with a hint where the next step is not obvious.
fn failure_message(backend: &Backend, error: &str) -> String {
    if matches!(backend, Backend::Replay(_))
        && error.contains("replay has no cassette for an agent call")
    {
        return format!(
            "{error}. Replay has no recorded agent reply for this message, owner, date and \
             set of documents, so the run stops there."
        );
    }
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn an_agent_replay_miss_explains_why_the_run_stopped() {
        let replay = Backend::Replay(PathBuf::from("evals/cassettes/v1"));
        let error = "replay has no cassette for an agent call";
        assert!(failure_message(&replay, error).contains("stops there"));
        assert_eq!(failure_message(&Backend::Live, error), error);
    }

    #[test]
    fn a_new_conversation_says_its_date_and_replay_its_mode() {
        let as_of = "2026-12-10".parse().unwrap();
        assert_eq!(intro(&Backend::Live, as_of), "*As of Dec 10, 2026.*\n\n");
        let replay = intro(&Backend::Replay(PathBuf::from("cassettes")), as_of);
        assert!(replay.contains("nothing is sent"), "{replay}");
        let mock = Backend::Mock(doc_packer_core::provider::MockProvider::new(Vec::new()));
        assert_eq!(intro(&mock, as_of), "*As of Dec 10, 2026.*\n\n");
    }
}
