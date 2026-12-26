//! The status bar's numbers (spec §6): the model in use, whether a fallback answered,
//! the session's cost and the last request's latency. Metadata only.

use std::sync::{Arc, Mutex, PoisonError};

use doc_packer_core::pricing::Pricing;
use doc_packer_core::provider::{ChatRequest, ContentPart, Provider};

/// What the status bar shows (spec §6): the model in use, whether a fallback answered,
/// the session's cost and the last request's latency.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MeterStats {
    /// The model of the last request that got a reply or was stopped by the user.
    pub model: Option<String>,
    /// Of the last reply: a stopped call's wait says nothing about the model.
    pub last_latency_ms: Option<u64>,
    /// The sum of every call whose model has a price.
    pub cost_usd: f64,
    /// Some call's model had no price, so `cost_usd` is too low.
    pub cost_unknown: bool,
    /// A classification this session came from the retry, the secondary model or the
    /// keyword rules.
    pub fallback: bool,
}

/// Counts model calls for the status bar. Lives as long as the app, so the cost is the
/// whole session's. Holds no text, names or paths: only model ids and numbers.
#[derive(Debug, Default)]
pub struct SessionMeter {
    stats: Mutex<MeterStats>,
}

impl SessionMeter {
    pub fn stats(&self) -> MeterStats {
        self.lock().clone()
    }

    /// One call that got a reply or was stopped by the user. `cost_usd` is `None` when the
    /// model has no price, `latency_ms` when the call was stopped.
    pub fn record_call(&self, model: &str, cost_usd: Option<f64>, latency_ms: Option<u64>) {
        let mut stats = self.lock();
        stats.model = Some(model.to_string());
        if latency_ms.is_some() {
            stats.last_latency_ms = latency_ms;
        }
        match cost_usd {
            Some(cost) => stats.cost_usd += cost,
            None => stats.cost_unknown = true,
        }
    }

    pub fn record_fallback(&self) {
        self.lock().fallback = true;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MeterStats> {
        // The numbers stay usable even if a thread panicked while holding the lock.
        self.stats.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What the footer shows: the session's cost, and nothing before the first model call.
pub fn cost_text(stats: &MeterStats) -> Option<String> {
    stats.model.as_ref()?;
    Some(if stats.cost_unknown {
        format!("≥ ${:.4}", stats.cost_usd)
    } else {
        format!("${:.4}", stats.cost_usd)
    })
}

/// The rest of spec §6's status, on hover over the cost: model, fallback, prices, latency.
pub fn details_text(stats: &MeterStats) -> Option<String> {
    let model = stats.model.as_ref()?;
    let short = model.rsplit('/').next().unwrap_or(model);
    let mut parts = vec![short.to_string()];
    if stats.fallback {
        parts.push("fallback used".to_string());
    }
    if stats.cost_unknown {
        parts.push("some prices unknown".to_string());
    }
    if let Some(ms) = stats.last_latency_ms {
        parts.push(format!("last call {ms} ms"));
    }
    Some(parts.join(" · "))
}

/// `provider`, recording the model, cost and latency of each reply and each stopped call.
pub fn metered(provider: &Provider, meter: Arc<SessionMeter>, pricing: Arc<Pricing>) -> Provider {
    provider
        .clone()
        .with_after_call(Arc::new(move |request, usage, latency_ms| {
            let cost = pricing.cost_usd(
                &request.model,
                usage.input_tokens,
                usage.output_tokens,
                image_count(request),
            );
            meter.record_call(&request.model, cost, latency_ms);
        }))
}

/// Images are priced per image, on top of the tokens.
fn image_count(request: &ChatRequest) -> u32 {
    let count = request
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .filter(|part| matches!(part, ContentPart::Image { .. }))
        .count();
    u32::try_from(count).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use doc_packer_core::provider::{
        ChatResponse, FinishReason, Message, MockProvider, MockStep, Usage,
    };
    use std::ops::ControlFlow;

    fn no_tokens() -> impl FnMut(&str) -> ControlFlow<()> {
        |_| ControlFlow::Continue(())
    }

    #[test]
    fn the_meter_sums_cost_and_keeps_the_last_model_and_latency() {
        let pricing = Pricing::from_toml(
            "[models.\"org/priced\"]\nprompt = 0.001\ncompletion = 0.002\nimage = 0.5\n",
        )
        .unwrap();
        let meter = Arc::new(SessionMeter::default());
        let answer = |latency_ms| {
            MockStep::Reply(ChatResponse {
                content: "ok".into(),
                tool_calls: Vec::new(),
                usage: Usage {
                    input_tokens: 10,
                    output_tokens: 5,
                    estimated: false,
                },
                finish_reason: FinishReason::Stop,
                latency_ms,
                ttft_ms: None,
            })
        };
        let mock = MockProvider::new(vec![answer(120), answer(80)]);
        let metered = metered(&Provider::mock(&mock), meter.clone(), Arc::new(pricing));
        metered
            .chat(
                &ChatRequest::new("org/priced", vec![Message::user("hi")]),
                &mut no_tokens(),
            )
            .unwrap();
        let image = ChatRequest::new(
            "org/priced",
            vec![Message::user_with_image("Read this.", "image/png", "AAAA")],
        );
        metered.chat(&image, &mut no_tokens()).unwrap();

        let stats = meter.stats();
        assert_eq!(stats.model.as_deref(), Some("org/priced"));
        // Latency is measured, so only the cost line can be checked exactly.
        let latency = stats.last_latency_ms.unwrap();
        // Twice 10 × 0.001 + 5 × 0.002, plus one image at 0.5.
        assert!((stats.cost_usd - 0.54).abs() < 1e-9, "{}", stats.cost_usd);
        assert!(!stats.cost_unknown);
        assert_eq!(cost_text(&stats).as_deref(), Some("$0.5400"));
        assert_eq!(
            details_text(&stats),
            Some(format!("priced · last call {latency} ms"))
        );
    }

    #[test]
    fn a_stopped_call_is_counted() {
        let pricing =
            Pricing::from_toml("[models.\"org/priced\"]\nprompt = 0.001\ncompletion = 0.002\n")
                .unwrap();
        let meter = Arc::new(SessionMeter::default());
        let mock = MockProvider::new(vec![MockStep::Stall]);
        let sent = mock.clone();
        let provider =
            Provider::mock(&mock).with_stop_check(Arc::new(move || !sent.bodies().is_empty()));
        let metered = metered(&provider, meter.clone(), Arc::new(pricing));

        // Eight characters: about two tokens at 0.001.
        let request = ChatRequest::new("org/priced", vec![Message::user("eight ch")]);
        assert!(metered.chat(&request, &mut no_tokens()).is_err());

        assert_eq!(cost_text(&meter.stats()).as_deref(), Some("$0.0020"));
        // The user's wait before Stop is not shown as a reply time.
        assert_eq!(details_text(&meter.stats()).as_deref(), Some("priced"));
    }

    #[test]
    fn an_unpriced_model_is_never_shown_as_free() {
        let meter = SessionMeter::default();
        meter.record_call("org/unknown", None, Some(300));
        meter.record_fallback();
        assert_eq!(cost_text(&meter.stats()).as_deref(), Some("≥ $0.0000"));
        assert_eq!(
            details_text(&meter.stats()).as_deref(),
            Some("unknown · fallback used · some prices unknown · last call 300 ms")
        );
        // Before the first call the footer shows nothing.
        assert_eq!(cost_text(&MeterStats::default()), None);
    }
}
