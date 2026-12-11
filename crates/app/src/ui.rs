//! Small styling helpers used by more than one view, so each look is written once.

use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::{
    App, ClickEvent, Div, Hsla, ParentElement as _, SharedString, Styled as _, Window, div,
};

/// A click callback a component keeps until it is drawn, as gpui-component's `Button` does.
pub type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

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
