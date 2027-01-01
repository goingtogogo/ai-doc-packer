//! Small styling helpers used by more than one view, so each look is written once.

use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, v_flex};
use gpui_kit::{
    Animation, AnimationElement, AnimationExt as _, App, ClickEvent, Div, ElementId, Hsla,
    ParentElement as _, SharedString, Styled as _, Window, div, ease_in_out, percentage,
};

use crate::theme::{color, tokens};

/// One turn of the hourglass and the rest after it.
const TURN_AND_REST: Duration = Duration::from_millis(2000);
/// The part of that time in which it turns.
const TURNING_SHARE: f32 = 0.4;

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

/// A quiet button that sits on the background, as in the top bar.
pub fn bar_button_look(cx: &App) -> ButtonCustomVariant {
    let colors = &tokens().colors;
    ButtonCustomVariant::new(cx)
        .hover(color(&colors.background).opacity(0.55))
        .active(color(&colors.tree_line))
}

/// `icon`, turning over, resting a moment and turning again. For a busy app only: it redraws
/// its view all the time. Stays still when macOS is set to reduce motion.
pub fn turning(icon: Icon) -> AnimationElement<Icon> {
    let animation = Animation::new(TURN_AND_REST)
        .repeat()
        .with_easing(turn_then_rest)
        .with_max_fps(30.0);
    // Half a turn: the hourglass looks the same upside down, so the next one starts unseen.
    icon.with_animation("turning", animation, |icon, turned| {
        icon.rotate(percentage(turned / 2.0))
    })
}

/// How far the icon has turned over, 0 to 1, at `time` (0 to 1) of [`TURN_AND_REST`].
fn turn_then_rest(time: f32) -> f32 {
    ease_in_out((time / TURNING_SHARE).min(1.0))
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

#[cfg(test)]
mod tests {
    use gpui_kit::assets::IconName;
    use gpui_kit::{Context, IntoElement, Render, TestAppContext};

    use super::*;

    struct Host {
        busy: bool,
        draws: usize,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.draws += 1;
            let icon = Icon::new(IconName::Hourglass);
            div().children(self.busy.then(|| turning(icon)))
        }
    }

    /// How often the view is drawn in one second.
    fn draws_in_a_second(busy: bool, reduce_motion: bool, cx: &mut TestAppContext) -> usize {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(reduce_motion);
        });
        let (host, cx) = cx.add_window_view(|_, _| Host { busy, draws: 0 });
        cx.run_until_parked();
        let before = host.read_with(cx, |host, _| host.draws);
        for _ in 0..20 {
            cx.executor().advance_clock(Duration::from_millis(50));
            cx.run_until_parked();
        }
        host.read_with(cx, |host, _| host.draws) - before
    }

    #[gpui_kit::test]
    fn the_hourglass_moves_only_while_busy(cx: &mut TestAppContext) {
        assert!(draws_in_a_second(true, false, cx) > 5);
        assert_eq!(draws_in_a_second(false, false, cx), 0);
        assert_eq!(draws_in_a_second(true, true, cx), 0);
    }

    #[test]
    fn it_turns_over_then_rests() {
        assert_eq!(turn_then_rest(0.0), 0.0);
        assert!((turn_then_rest(TURNING_SHARE / 2.0) - 0.5).abs() < 0.01);
        assert_eq!(turn_then_rest(TURNING_SHARE), 1.0);
        assert_eq!(turn_then_rest(0.9), 1.0);
    }
}
