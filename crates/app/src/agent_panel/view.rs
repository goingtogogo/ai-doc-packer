//! Drawing the agent panel: pack buttons, status, notices, the Plan card and the input.

use std::sync::atomic::Ordering;

use aidm_core::agent::UndoProposal;
use aidm_core::verify::ItemStatus;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};

use crate::agent_panel::{AgentPanel, Ending, PROVIDER_NOTICE, PanelEvent};
use crate::backend::Backend;
use crate::pipeline::{FileLink, Message};
use crate::plan_card::PlanCard;

impl AgentPanel {
    pub(super) fn render_packs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut row = h_flex().gap_2().flex_wrap();
        for (ix, pack) in self.packs.iter().enumerate() {
            let message = Message::button(pack);
            row = row.child(
                Button::new(("pack", ix))
                    .label(pack.name.clone())
                    .disabled(self.is_busy())
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(PanelEvent::RunRequested(message.clone()))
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
        } else if !self.transcript.text().is_empty() || self.ending.is_some() {
            row = row.child(
                Button::new("new-chat")
                    .label("New chat")
                    .disabled(self.file_busy)
                    .on_click(cx.listener(|panel, _, _, cx| panel.clear(cx))),
            );
        }
        if let Some(err) = &self.setup_error {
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

    /// `● Classifying 3/12` while a message runs.
    pub(super) fn render_status(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let status = self.status.as_ref()?;
        let mut text = format!("● {status}");
        if let Some((done, total)) = self.progress {
            text.push_str(&format!(" {done}/{total}"));
        }
        Some(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(text),
        )
    }

    /// The first-run notice (spec §11), shown once, before the first live send. Until
    /// it is answered, the waiting model call sends nothing.
    pub(super) fn render_notice(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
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
    pub(super) fn render_file_actions(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
    pub(super) fn render_file_note(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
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

    pub(super) fn render_ending(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let element = match self.ending.as_ref()? {
            Ending::Replied(reply) => {
                let mut column = v_flex().gap_2();
                if !reply.links.is_empty() {
                    column = column.child(render_links(&reply.links, cx));
                }
                if let Some(undo) = reply.undo {
                    column = column.child(render_undo_offer(undo, self.is_busy(), cx));
                }
                if let Some(card) = &reply.card {
                    column = column
                        .child(render_card(card, cx))
                        .child(self.render_file_actions(cx));
                }
                column.into_any_element()
            }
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

/// The note at the top of a new conversation.
pub(super) fn intro(backend: &Backend, as_of: chrono::NaiveDate) -> String {
    let mode = match backend {
        Backend::Live => String::new(),
        Backend::Replay(dir) => format!(
            " Replay mode: answers come from the recordings in `{}`; nothing is sent.",
            dir.display()
        ),
        Backend::Mock(_) => " Mock mode: answers come from a script; nothing is sent.".into(),
    };
    format!("*As of {as_of}.{mode}*\n\n")
}

/// The files an answer cites, each to open or show in Finder.
pub(super) fn render_links(links: &[FileLink], cx: &mut Context<AgentPanel>) -> impl IntoElement {
    let mut column = v_flex().gap_1();
    for (ix, link) in links.iter().enumerate() {
        let open = link.path.clone();
        let reveal = link.path.clone();
        column = column.child(
            h_flex()
                .gap_2()
                .text_sm()
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .child(format!("[{}] {}", link.id, link.name)),
                )
                .child(
                    Button::new(("open-file", ix))
                        .label("Open")
                        .on_click(cx.listener(move |_, _, _, cx| cx.open_with_system(&open))),
                )
                .child(
                    Button::new(("reveal-file", ix))
                        .label("Show in Finder")
                        .on_click(cx.listener(move |_, _, _, cx| cx.reveal_path(&reveal))),
                ),
        );
    }
    column
}

/// The agent proposed an undo: nothing is removed until the user clicks.
pub(super) fn render_undo_offer(
    undo: UndoProposal,
    busy: bool,
    cx: &mut Context<AgentPanel>,
) -> impl IntoElement {
    v_flex()
        .gap_2()
        .p_2()
        .border_1()
        .border_color(cx.theme().warning)
        .rounded_md()
        .child(format!(
            "Undo the last apply? It removes the {} copies it made that are unchanged. \
             Nothing is removed until you click.",
            undo.files
        ))
        .child(
            h_flex().gap_2().child(
                Button::new("confirm-undo")
                    .label("Undo apply")
                    .disabled(busy)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(PanelEvent::UndoRequested(Some(undo.operation_id)))
                    })),
            ),
        )
}

/// The Plan card: per requirement its status, chosen files, the model's reason and any
/// check that did not pass.
pub(super) fn render_card(card: &PlanCard, cx: &mut Context<AgentPanel>) -> impl IntoElement {
    let theme = cx.theme();
    let mut list = v_flex()
        .gap_3()
        .p_3()
        .border_1()
        .border_color(theme.border)
        .rounded_md()
        .child(div().text_lg().child(format!("Plan: {}", card.pack.name)));
    if let Some(warning) = &card.warning {
        list = list.child(
            div()
                .text_sm()
                .text_color(theme.warning)
                .child(format!("⚠ {warning}")),
        );
    }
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

/// The error line, with a hint where the next step is not obvious.
pub(super) fn failure_message(backend: &Backend, error: &str) -> String {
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
            .child(Input::new(&self.input))
    }
}
