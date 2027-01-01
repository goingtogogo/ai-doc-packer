//! The bar over the file list while the files get their labels.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::{
    Context, Div, FontWeight, InteractiveElement as _, ParentElement as _, Styled as _, div, px,
    relative,
};

use crate::theme::{color, tokens};
use crate::ui::bar_button_look;
use crate::workspace::Workspace;

const BUTTON_PADDING: f32 = 8.0;

impl Workspace {
    /// `None` also until it is known that a file needs a label, or the list would jump.
    pub(super) fn labelling_bar(&self, cx: &Context<Self>) -> Option<Div> {
        let job = self.library.read(cx).job().filter(|job| job.classifying)?;
        let (_, done, total) = job.progress();
        if total == 0 {
            return None;
        }
        let stopping = job.stop_requested();
        let what = title(stopping, self.panel.read(cx).notice_waiting());
        let library = self.library.clone();
        // The run stops before its next file, which can take a moment on a large one.
        let cancel = (!stopping).then(|| {
            Button::new("cancel-labelling")
                .custom(bar_button_look(cx))
                .label("Cancel")
                .underline()
                // Its text ends where the bar does.
                .px(px(BUTTON_PADDING))
                .mr(px(-BUTTON_PADDING))
                .on_click(move |_, _, cx| {
                    library.update(cx, |library, cx| library.cancel_index(cx))
                })
        });
        let line = h_flex()
            .w_full()
            .h(px(tokens().layout.line_height))
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(what),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_2()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("{done} of {total}"))
                    .children(cancel),
            );
        let accent = color(&tokens().colors.accent);
        let bar = div()
            .w_full()
            .h(px(10.0))
            .rounded(px(5.0))
            .overflow_hidden()
            .bg(accent.opacity(0.1))
            .child(
                div()
                    .debug_selector(|| "labelling-done".into())
                    .h_full()
                    .w(relative(done as f32 / total as f32))
                    .rounded(px(5.0))
                    .bg(accent),
            );
        Some(
            v_flex()
                .debug_selector(|| "labelling-bar".into())
                .flex_shrink_0()
                .w_full()
                .px(px(18.0))
                .py(px(16.0))
                .gap(px(10.0))
                .border_b_1()
                .border_color(cx.theme().border)
                .child(line)
                .child(bar),
        )
    }
}

fn title(stopping: bool, notice_waiting: bool) -> &'static str {
    if stopping {
        "Cancelling"
    } else if notice_waiting {
        "Waiting for your OK in the chat"
    } else {
        "Reading your documents"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bar_says_when_it_waits_for_the_user_or_stops() {
        assert_eq!(title(false, false), "Reading your documents");
        assert_eq!(title(false, true), "Waiting for your OK in the chat");
        assert_eq!(title(true, true), "Cancelling");
    }
}
