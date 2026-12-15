//! Small styling helpers used by more than one view, so each look is written once.

use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::{
    App, ClickEvent, Div, ElementId, Hsla, ParentElement as _, SharedString, Styled as _, Window,
    div,
};

use crate::theme::{color, tokens};

/// A click callback a component keeps until it is drawn, as gpui-component's `Button` does.
pub type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// A solid black button with white text: the send button and the main action of a screen.
pub fn dark_button(id: impl Into<ElementId>, cx: &App) -> Button {
    let text = color(&tokens().colors.text);
    let dark = ButtonCustomVariant::new(cx)
        .color(text)
        .foreground(cx.theme().background)
        .hover(text.opacity(0.85))
        .active(text.opacity(0.7));
    // The custom style fills with a 20% tint; the bg makes it solid black.
    Button::new(id).custom(dark).bg(text)
}

/// A small grey line: hints, counts, side notes.
pub fn hint(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

/// A line in `color` that wraps at its parent's width. Without `w_full` a long line takes
/// its own length and runs off the panel.
pub fn wrapping_line(text: impl Into<SharedString>, color: Hsla) -> Div {
    div().w_full().text_color(color).child(text.into())
}

/// A rounded box with a coloured border, for questions the user must answer.
pub fn notice_box(border: Hsla) -> Div {
    v_flex()
        .gap_2()
        .p_2()
        .border_1()
        .border_color(border)
        .rounded_md()
}
