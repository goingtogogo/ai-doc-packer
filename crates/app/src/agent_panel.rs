//! The agent panel (issue #4): markdown streamed token by token from a fake in-process stream,
//! and an input box underneath. Default gpui-component styling only; no design work yet.

use std::time::Duration;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::component::v_flex;
use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, ScrollHandle, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window,
    div,
};

use crate::stream::{FakeStream, REPEAT_ENV, fake_reply, repeat_count, reply_to};

/// Pause between tokens. Roughly the pace of a fast hosted model, so the spike shows
/// whether re-parsing and re-drawing on every token stays smooth.
const TOKEN_DELAY: Duration = Duration::from_millis(30);

pub struct AgentPanel {
    /// The markdown shown in the panel. `push_str` appends a token and hands only that new
    /// text to the component's background parser.
    markdown: Entity<TextViewState>,
    input: Entity<InputState>,
    /// Lets each token scroll the panel to the bottom, so the newest text stays in view.
    scroll: ScrollHandle,
    /// Tokens waiting to be shown. Kept here, not inside the task, so replacing the task never
    /// loses or reorders text.
    queue: FakeStream,
    /// How many times each fake reply plays (`AIDM_STREAM_REPEAT`, read once at start-up).
    repeat: usize,
    /// Moves one token from `queue` to the panel per tick. GPUI cancels a task when it is
    /// dropped, so it must be kept in a field or it would stop at once.
    _ticker: Task<()>,
    /// Keeps the Enter handler alive for as long as the panel exists.
    _subscriptions: Vec<Subscription>,
}

impl AgentPanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let markdown = cx.new(|cx| TextViewState::markdown("", cx));
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Ask about your documents (⌘K)"));

        let repeat = repeat_count(std::env::var(REPEAT_ENV).ok().as_deref());
        let subscriptions = vec![cx.subscribe_in(&input, window, Self::on_input_event)];

        let mut panel = Self {
            markdown,
            input,
            scroll: ScrollHandle::new(),
            // Stream a reply on launch, so streaming can be checked without typing anything.
            queue: FakeStream::new(&fake_reply(repeat)),
            repeat,
            _ticker: Task::ready(()),
            _subscriptions: subscriptions,
        };
        panel.start_ticker(cx);
        panel
    }

    /// Moves keyboard focus to the input box (bound to ⌘K).
    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    fn on_input_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let InputEvent::PressEnter { .. } = event {
            let prompt = input.read(cx).value();
            if let Some(text) = reply_to(&prompt, self.repeat) {
                input.update(cx, |input, cx| input.set_value("", window, cx));
                self.queue.push_text(&text);
                self.start_ticker(cx);
            }
        }
    }

    /// Starts showing queued tokens, one every `TOKEN_DELAY`, until the queue is empty.
    /// Calling it while a ticker runs just replaces that ticker: the tokens live in `queue`,
    /// so nothing is lost and the order is kept.
    fn start_ticker(&mut self, cx: &mut Context<Self>) {
        self._ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TOKEN_DELAY).await;
                let more = this.update(cx, |panel, cx| panel.show_next_token(cx));
                // Stop once the queue is empty (`Ok(false)`) or the panel is gone (`Err`,
                // the window was closed).
                if !matches!(more, Ok(true)) {
                    break;
                }
            }
        });
    }

    /// Moves one token from the queue to the panel. Returns false when the queue was empty.
    fn show_next_token(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(token) = self.queue.next_token() else {
            return false;
        };
        self.markdown
            .update(cx, |markdown, cx| markdown.push_str(&token, cx));
        // Keeps the newest text in view.
        self.scroll.scroll_to_bottom();
        cx.notify();
        true
    }
}

impl Render for AgentPanel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .p_4()
            .gap_2()
            .child(
                div()
                    .id("agent-markdown")
                    .flex_1()
                    .w_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(TextView::new(&self.markdown)),
            )
            .child(Input::new(&self.input))
    }
}
