//! Drawing the agent panel: status, notices, the reply and the input. The pack buttons
//! are drawn in the top bar, from here.

use std::sync::atomic::Ordering;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::text::{MarkdownExtensions, TextView};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Window, div, img, px,
};

use gpui_kit::assets::IconName as AssetIcon;

use crate::agent_panel::components::{FileLinks, PlanCardView, UndoOffer};
use crate::agent_panel::{AgentPanel, Ending, PROVIDER_NOTICE, PanelEvent};
use crate::assets::APP_ICON;
use crate::chat::STEP_KINDS;
use crate::pipeline::Message;
use crate::theme::{color, tokens};

/// The line height of a notice's small text, shared by its icon box.
const NOTICE_LINE: f32 = 20.0;

/// The side padding gpui-kit gives a standard button (`px_2p5`), for lining buttons up.
pub const BUTTON_PADDING: f32 = 10.0;
use crate::ui::{dark_button, hint, notice_box, turning, wrapping_line};

impl AgentPanel {
    /// New chat, at the right of the top bar. A run is stopped from the message box.
    pub fn render_top_buttons(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self.is_empty_chat();
        let new_chat = Button::new("new-chat")
            .ghost()
            .icon(IconName::Plus)
            .label("New chat")
            .disabled(empty || self.file_busy || self.running)
            .on_click(cx.listener(|panel, _, _, cx| panel.clear(cx)));
        h_flex().w_full().child(div().flex_1()).child(new_chat)
    }

    /// One chip per pack over the message box: a click starts that pack's run.
    fn render_suggestions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut row = h_flex().w_full().flex_wrap().gap_1p5();
        for (ix, pack) in self.packs.iter().enumerate() {
            let message = Message::button(pack);
            row = row.child(
                Button::new(("pack", ix))
                    .outline()
                    .rounded_full()
                    .icon(pack_icon(&pack.id))
                    .label(pack.name.clone())
                    .disabled(self.is_busy())
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(PanelEvent::RunRequested(message.clone()))
                    })),
            );
        }
        row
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
                .child(turning(
                    Icon::new(AssetIcon::Hourglass).size_3().flex_shrink_0(),
                ))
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

    /// Nothing said yet: the chat shows the logo instead.
    fn is_empty_chat(&self) -> bool {
        self.transcript.text().is_empty() && self.ending.is_none() && self.pending_owner.is_none()
    }

    /// Asks for the owner name right in the chat; Save sends the message that asked.
    fn render_owner_prompt(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        self.pending_owner.as_ref()?;
        Some(
            notice_box(cx.theme().border)
                .child("What is your name, as it is written on your documents?")
                .child(hint("The name on each document is checked against it.", cx))
                .child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().child(
                            Input::new(&self.owner_input).bg(color(&tokens().colors.background)),
                        ))
                        .child(
                            Button::new("save-owner")
                                .primary()
                                .label("Save")
                                .on_click(cx.listener(|panel, _, _, cx| panel.save_owner(cx))),
                        ),
                ),
        )
    }

    /// Apply, Export and Undo under the Plan card.
    fn render_file_actions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.running || self.file_busy;
        let buttons = h_flex()
            .flex_wrap()
            .gap_2()
            .child(
                Button::new("apply-plan")
                    .primary()
                    .label("Apply… (⌘↩)")
                    .disabled(busy)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PanelEvent::ApplyRequested))),
            )
            .child(
                Button::new("export-pdf")
                    .outline()
                    .label("Export as PDF…")
                    .disabled(busy)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PanelEvent::ExportRequested))),
            )
            .child(
                Button::new("undo-apply")
                    .ghost()
                    .label("Undo (⌘Z)")
                    .disabled(busy || self.operations.is_empty())
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PanelEvent::UndoRequested(None)))),
            );
        let mut column = v_flex().gap_1().child(buttons);
        if self.file_busy {
            column = column.child(div().text_sm().child("Working…"));
        }
        column
    }

    /// What the last Apply, Export or Undo did. Shown with or without a Plan card, since ⌘Z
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
        let hourglass = Icon::new(AssetIcon::Hourglass).size_3p5();
        let element = match self.ending.as_ref()? {
            Ending::Replied(reply) => {
                let mut column = v_flex().gap_3();
                if !reply.links.is_empty() {
                    column = column.child(FileLinks {
                        links: reply.links.clone(),
                        panel: cx.entity(),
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
            Ending::Notice(message) => h_flex()
                .gap_1p5()
                .items_start()
                .text_sm()
                .line_height(px(NOTICE_LINE))
                .text_color(cx.theme().muted_foreground)
                // A box one text line tall, so the icon sits centred on the first line.
                .child(
                    h_flex()
                        .h(px(NOTICE_LINE))
                        .flex_shrink_0()
                        .child(if self.is_busy() {
                            turning(hourglass).into_any_element()
                        } else {
                            // The message can stay after the work ends.
                            hourglass.into_any_element()
                        }),
                )
                .child(div().flex_1().min_w_0().child(message.clone()))
                .into_any_element(),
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
            // Room between the last reply and the pack chips under the chat.
            .pb_6()
            .child(TextView::new(&self.markdown).markdown_extensions(chat_markdown()));
        // An empty chat shows the logo and one line under it, in the middle.
        let empty = self.is_empty_chat();
        if empty {
            body = v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .child(img(APP_ICON).size(px(tokens().layout.empty_chat_icon)))
                .child(
                    div()
                        .max_w_64()
                        .text_center()
                        .text_color(color(&tokens().colors.accent))
                        .child(
                            "Ask anything about your documents, or have me put together a pack.",
                        ),
                );
        }
        if let Some(ending) = self.render_ending(cx) {
            body = body.child(ending);
        }
        body = body
            .children(self.render_owner_prompt(cx))
            .children(self.render_file_note(cx));
        v_flex()
            .size_full()
            .px(px(tokens().layout.chat_padding_x))
            // No bottom padding: the message box ends where the file card does.
            .pt_3()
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
            .child(self.render_suggestions(cx))
            .child(self.render_input(cx))
    }
}

impl AgentPanel {
    /// The message box: large height, slightly small text, the same corners as the search box.
    fn render_input(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // One round black button: an arrow sends, a square stops the run under way.
        let send = dark_button("send", cx).small().rounded_full();
        let send = if self.running {
            let stop = self.stop.clone();
            send.icon(AssetIcon::Square)
                .on_click(cx.listener(move |_, _, _, cx| {
                    stop.store(true, Ordering::Relaxed);
                    cx.notify();
                }))
        } else {
            send.icon(IconName::ArrowUp)
                .on_click(cx.listener(|this, _, _, cx| this.send(cx)))
        };
        Input::new(&self.input)
            .large()
            // One px under body text: smaller than the large default, still easy to read.
            .text_size(px(tokens().font.base - 1.0))
            .rounded(cx.theme().radius)
            .bg(color(&tokens().colors.background))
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

/// The agent's steps (`chat::tool_step`): a small muted line with the step's icon, so they
/// read apart from its words.
fn chat_markdown() -> MarkdownExtensions {
    let mut extensions = MarkdownExtensions::default();
    for kind in STEP_KINDS {
        extensions = extensions.block_surface(kind, move |_, cx| {
            h_flex()
                .gap_1p5()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(Icon::new(step_icon(kind)).size_3p5().flex_shrink_0())
        });
    }
    extensions
}

fn step_icon(kind: &str) -> AssetIcon {
    match kind {
        "search" => AssetIcon::FileSearch,
        "read" => AssetIcon::ScanText,
        "classify" => AssetIcon::Tag,
        "check" => AssetIcon::ListChecks,
        "plan" => AssetIcon::ClipboardList,
        "undo" => AssetIcon::Undo2,
        _ => AssetIcon::Wrench,
    }
}
