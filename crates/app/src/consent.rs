//! The first-run notice (spec §7.2, §11): document text and images are sent to the
//! provider. Every model call waits behind it until the user has answered.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use doc_packer_core::provider::{Provider, ProviderConfig};

/// How often a thread waiting for the user's answer to the notice checks the stop button.
const CONSENT_POLL: Duration = Duration::from_millis(100);

/// The user's answer to the first-run notice: document text and images are sent to the
/// provider (spec §7.2, §11). Shared by the panel and the background thread.
#[derive(Debug, Default)]
pub struct Consent {
    state: Mutex<ConsentState>,
    changed: Condvar,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum ConsentState {
    #[default]
    NotAsked,
    /// A model call is held until the user answers.
    Waiting,
    /// Sends may go out. The app stores the answer, so it is asked once per install.
    Allowed,
    /// Nothing sent this run; asked again on the next run.
    Refused,
}

impl Consent {
    /// Already answered "yes", for tests about the steps rather than the notice.
    #[cfg(test)]
    pub fn allowed() -> Consent {
        let consent = Consent::default();
        consent.answer(true);
        consent
    }

    /// As if a model call had just asked.
    #[cfg(test)]
    pub fn ask(&self) {
        *self.state.lock().unwrap() = ConsentState::Waiting;
    }

    /// True while a model call waits for the user: the panel shows the notice then.
    pub fn is_waiting(&self) -> bool {
        self.state() == ConsentState::Waiting
    }

    /// The user's answer, from the notice's buttons.
    pub fn answer(&self, allow: bool) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        *state = if allow {
            ConsentState::Allowed
        } else {
            ConsentState::Refused
        };
        self.changed.notify_all();
    }

    /// Called when a run starts: a "no" counts for one run only.
    pub fn start_run(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(*state, ConsentState::Refused | ConsentState::Waiting) {
            *state = ConsentState::NotAsked;
        }
    }

    fn state(&self) -> ConsentState {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Blocks until the user answers or presses Stop. True means send.
    fn wait_for_answer(&self, stop: &AtomicBool) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if *state == ConsentState::NotAsked {
            *state = ConsentState::Waiting;
        }
        while *state == ConsentState::Waiting {
            if stop.load(Ordering::Relaxed) {
                // Not answered: the notice goes away and is asked again on the next send.
                *state = ConsentState::NotAsked;
                return false;
            }
            // A timeout, not a plain wait, so Stop is noticed without an answer.
            state = self
                .changed
                .wait_timeout(state, CONSENT_POLL)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        *state == ConsentState::Allowed
    }
}

/// Holds each call until the user has seen the first-run notice, so nothing leaves the
/// Mac before that. A "no" fails the call as cancelled, and Stop ends it at any point.
pub fn notice_gate(provider: &Provider, consent: Arc<Consent>, stop: Arc<AtomicBool>) -> Provider {
    let stop_pressed = stop.clone();
    provider
        .clone()
        .with_before_send(Arc::new(move || consent.wait_for_answer(&stop)))
        .with_stop_check(Arc::new(move || stop_pressed.load(Ordering::Relaxed)))
}

/// `notice_gate`, except for a model on this Mac: nothing is sent, so there is nothing to
/// ask. It does not count as a "yes" for a hosted model later.
pub fn send_gate(
    provider: &Provider,
    config: &ProviderConfig,
    consent: Arc<Consent>,
    stop: Arc<AtomicBool>,
) -> Provider {
    if !config.runs_on_this_mac() {
        return notice_gate(provider, consent, stop);
    }
    provider
        .clone()
        .with_stop_check(Arc::new(move || stop.load(Ordering::Relaxed)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use doc_packer_core::provider::{
        ChatRequest, ChatResponse, FinishReason, Message, MockProvider, MockStep, ProviderError,
        Usage,
    };
    use std::ops::ControlFlow;

    fn reply(content: &str) -> MockStep {
        MockStep::Reply(ChatResponse {
            content: content.to_string(),
            tool_calls: Vec::new(),
            usage: Usage::default(),
            finish_reason: FinishReason::Stop,
            latency_ms: 1,
            ttft_ms: None,
        })
    }

    fn image_request() -> ChatRequest {
        ChatRequest::new(
            "m",
            vec![Message::user_with_image("read", "image/png", "AAAA")],
        )
    }

    fn no_tokens() -> impl FnMut(&str) -> ControlFlow<()> {
        |_| ControlFlow::Continue(())
    }

    fn text_request() -> ChatRequest {
        ChatRequest::new("m", vec![Message::user("hello")])
    }

    #[test]
    fn the_first_text_send_waits_for_the_notice() {
        let mock = Arc::new(MockProvider::new(vec![reply("ok")]));
        let consent = Arc::new(Consent::default());
        let stop = Arc::new(AtomicBool::new(false));
        let worker = {
            let (mock, consent, stop) = (mock.clone(), consent.clone(), stop.clone());
            std::thread::spawn(move || {
                let gate = notice_gate(&Provider::mock(&mock), consent.clone(), stop.clone());
                gate.chat(&text_request(), &mut no_tokens())
            })
        };
        while !consent.is_waiting() {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(mock.requests().is_empty());

        consent.answer(true);

        assert!(worker.join().unwrap().is_ok());
        assert_eq!(mock.requests().len(), 1);
    }

    #[test]
    fn an_answered_notice_lets_requests_through_without_asking() {
        let mock = MockProvider::new(vec![reply("ok")]);
        let consent = Arc::new(Consent::allowed());
        let stop = Arc::new(AtomicBool::new(false));
        let gate = notice_gate(&Provider::mock(&mock), consent.clone(), stop.clone());
        assert!(gate.chat(&text_request(), &mut no_tokens()).is_ok());
        assert!(!consent.is_waiting());
    }

    #[test]
    fn an_image_waits_for_the_notice_before_it_is_sent() {
        let mock = Arc::new(MockProvider::new(vec![reply("text"), reply("more")]));
        let consent = Arc::new(Consent::default());
        let stop = Arc::new(AtomicBool::new(false));

        let worker = {
            let (mock, consent, stop) = (mock.clone(), consent.clone(), stop.clone());
            std::thread::spawn(move || {
                let gate = notice_gate(&Provider::mock(&mock), consent.clone(), stop.clone());
                gate.chat(&image_request(), &mut no_tokens())
            })
        };
        // The notice is up and nothing has gone to the provider yet.
        while !consent.is_waiting() {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(mock.requests().is_empty());

        consent.answer(true);
        assert!(worker.join().unwrap().is_ok());
        assert_eq!(mock.requests().len(), 1);

        // Allowed once means allowed for the session: no second notice.
        let gate = notice_gate(&Provider::mock(&mock), consent.clone(), stop.clone());
        assert!(gate.chat(&image_request(), &mut no_tokens()).is_ok());
    }

    #[test]
    fn a_refused_image_is_never_sent_and_is_asked_again_next_run() {
        let mock = MockProvider::new(vec![reply("never")]);
        let consent = Arc::new(Consent::default());
        let stop = Arc::new(AtomicBool::new(false));
        consent.start_run();
        // The user said no to an earlier notice in this run.
        consent.answer(false);
        let gate = notice_gate(&Provider::mock(&mock), consent.clone(), stop.clone());

        let result = gate.chat(&image_request(), &mut no_tokens());

        assert!(matches!(result, Err(ProviderError::Cancelled { .. })));
        assert!(mock.requests().is_empty());
        consent.start_run();
        assert_eq!(consent.state(), ConsentState::NotAsked);
    }

    #[test]
    fn stop_ends_the_wait_for_the_notice() {
        let mock = MockProvider::new(vec![reply("never")]);
        let consent = Arc::new(Consent::default());
        let stop = Arc::new(AtomicBool::new(true));
        let gate = notice_gate(&Provider::mock(&mock), consent.clone(), stop.clone());

        let result = gate.chat(&image_request(), &mut no_tokens());

        assert!(matches!(result, Err(ProviderError::Cancelled { .. })));
        assert!(mock.requests().is_empty());
        assert!(!consent.is_waiting());
    }

    #[test]
    fn a_model_on_this_mac_never_asks_and_never_answers_for_a_hosted_one() {
        let mock = MockProvider::new(vec![reply("ok")]);
        let consent = Arc::new(Consent::default());
        let config = ProviderConfig {
            base_url: "http://127.0.0.1:8089/v1".to_string(),
            ..ProviderConfig::default()
        };
        let stop = Arc::new(AtomicBool::new(false));
        let gate = send_gate(&Provider::mock(&mock), &config, consent.clone(), stop);
        let answer = gate.chat(&image_request(), &mut |_| ControlFlow::Continue(()));
        assert_eq!(answer.unwrap().content, "ok");
        assert_eq!(consent.state(), ConsentState::NotAsked);
    }
}
