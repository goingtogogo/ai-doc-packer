//! Drawing the agent panel: status, notices, the reply and the input. The pack buttons
//! are drawn in the top bar, from here.

use std::sync::atomic::Ordering;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use gpui_kit::assets::IconName as AssetIcon;

use crate::agent_panel::components::{FileLinks, PlanCardView, UndoOffer};
use crate::agent_panel::{AgentPanel, Ending, PROVIDER_NOTICE, PanelEvent};
use crate::pipeline::Message;
use crate::theme::tokens;
use crate::ui::{hint, notice_box, wrapping_line};

impl AgentPanel {
    /// The pack buttons, then Stop or New chat, for the top bar.
    pub fn render_top_buttons(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut row = h_flex().w_full().gap_1();
        for (ix, pack) in self.packs.iter().enumerate() {
            let message = Message::button(pack);
            row = row.child(
                Button::new(("pack", ix))
                    .ghost()
                    .small()
                    .icon(pack_icon(&pack.id))
                    .label(pack.name.clone())
                    .disabled(self.is_busy())
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(PanelEvent::RunRequested(message.clone()))
                    })),
            );
        }
        // Set apart from the packs: it clears the chat, it doesn't start a run.
        let end = if self.running {
            let stop = self.stop.clone();
            Button::new("stop-run")
                .small()
                .danger()
                .label("Stop")
                .on_click(cx.listener(move |_, _, _, cx| {
                    stop.store(true, Ordering::Relaxed);
                    cx.notify();
                }))
        } else {
            let empty = self.transcript.text().is_empty() && self.ending.is_none();
            Button::new("new-chat")
                .ghost()
                .small()
                .icon(IconName::Plus)
                .label("New chat")
                .disabled(empty || self.file_busy)
                .on_click(cx.listener(|panel, _, _, cx| panel.clear(cx)))
        };
        row.child(div().flex_1()).child(end)
    }

    /// `● Classifying 3/12` while a message runs.
    fn render_status(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let status = self.status.as_ref()?;
        let mut text = status.to_lowercase();
        if let Some((done, total)) = self.progress {
            text.push_str(&format!(" {done}/{total}"));
        }
        Some(
            h_flex()
                .gap_1p5()
                .text_color(cx.theme().muted_foreground)
                .child(Icon::new(AssetIcon::Hourglass).size_3().flex_shrink_0())
                .child(hint(text, cx)),
        )
    }

    /// The first-run notice (spec §11), shown once, before the first live send: from a
    /// message or from classifying a new folder. Until it is answered, nothing is sent.
    fn render_notice(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if !self.consent.is_waiting() {
            return None;
        }
        let allow = self.consent.clone();
        let refuse = self.consent.clone();
        let stop = self.stop.clone();
        Some(
            notice_box(cx.theme().warning)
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
                                cx.emit(PanelEvent::NoticeRefused);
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
                    .ghost()
                    .label("Undo (⌘Z)")
                    .disabled(busy || self.last_operation.is_none())
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PanelEvent::UndoRequested(None)))),
            );
        let mut column = v_flex().gap_1().child(buttons);
        if self.file_busy {
            column = column.child(div().text_sm().child("Working…"));
        }
        column
    }

    /// What the last Apply or Undo did. Shown with or without a Plan card, since ⌘Z
    /// works after a later message too.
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
            Ending::Replied(reply) => {
                let mut column = v_flex().gap_2();
                if !reply.links.is_empty() {
                    column = column.child(FileLinks {
                        links: reply.links.clone(),
                    });
                }
                if let Some(undo) = reply.undo {
                    let operation = undo.operation_id;
                    column = column.child(UndoOffer {
                        files: undo.files,
                        busy: self.is_busy(),
                        on_confirm: Box::new(cx.listener(move |_, _, _, cx| {
                            cx.emit(PanelEvent::UndoRequested(Some(operation)))
                        })),
                    });
                }
                if let Some(card) = &reply.card {
                    column = column
                        .child(PlanCardView { card: card.clone() })
                        .child(self.render_file_actions(cx));
                }
                column.into_any_element()
            }
            Ending::Stopped => div()
                .text_color(cx.theme().muted_foreground)
                .child("Stopped. Documents classified so far are kept.")
                .into_any_element(),
            Ending::Failed(message) => {
                wrapping_line(message.clone(), cx.theme().danger).into_any_element()
            }
        };
        Some(element)
    }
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
            .p_3()
            .gap_2()
            .children(
                self.setup_error
                    .as_ref()
                    .map(|err| wrapping_line(err.clone(), cx.theme().danger)),
            )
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
            .children(self.render_status(cx))
            .child(self.render_input(cx))
    }
}

impl AgentPanel {
    /// The message box: large height, slightly small text, the same corners as the search box.
    fn render_input(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let can_send = !self.running;
        let send = Button::new("send")
            .icon(IconName::ArrowUp)
            .primary()
            .small()
            .rounded_full()
            .disabled(!can_send)
            .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)));
        Input::new(&self.input)
            .large()
            // One px under body text: smaller than the large default, still easy to read.
            .text_size(px(tokens().font.base - 1.0))
            .rounded(cx.theme().radius)
            .suffix(send)
    }
}

/// A plain hint of what each built-in pack is for; any other pack gets a document.
fn pack_icon(pack_id: &str) -> IconName {
    match pack_id {
        "uk-visa" => IconName::Globe,
        "rental" => IconName::Building2,
        _ => IconName::FileText,
    }
}
