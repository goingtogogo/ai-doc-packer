//! Drawing the last step: a card for each AI, and under them what the clicked one needs.

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, BoxShadow, Context, Div, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Styled as _, div, point, px,
};

use super::view::{CONTROL, WIDEST};
use crate::settings::ModelChoice;
use crate::theme::{color, tokens};
use crate::ui::{bar_button_look, dark_button, wrapping_line};
use crate::workspace::Workspace;

/// What a card says about its AI.
struct Card {
    model: ModelChoice,
    icon: AssetIcon,
    place: &'static str,
    recommended: bool,
    name: &'static str,
    tags: &'static [&'static str],
    documents: &'static str,
}

const QWEN: Card = Card {
    model: ModelChoice::ThisMac,
    icon: AssetIcon::LaptopMinimal,
    place: "On this Mac",
    recommended: true,
    name: "Qwen",
    tags: &["Private", "Free", "No API key"],
    documents: "Your documents never leave your Mac.",
};

const DEEPSEEK: Card = Card {
    model: ModelChoice::Hosted,
    icon: AssetIcon::Cloud,
    place: "Cloud",
    recommended: false,
    name: "DeepSeek",
    tags: &["Faster", "API key"],
    documents: "Your documents are sent to Nebius.",
};

impl Workspace {
    pub(super) fn ai_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let picked = self.onboarding.picked;
        // Asked again at each draw, so the button is back once the files are there.
        let missing = (picked == Some(ModelChoice::ThisMac))
            .then_some(self.onboarding.qwen_missing)
            .and_then(|missing| missing());
        let use_qwen = missing.is_none().then(|| {
            dark_button("use-qwen", cx)
                .label("Use Qwen")
                .on_click(cx.listener(|this, _, window, cx| this.use_qwen(window, cx)))
        });
        let use_deepseek = (picked != Some(ModelChoice::Hosted)).then(|| {
            Button::new("use-deepseek")
                .outline()
                .label("Use DeepSeek")
                .on_click(cx.listener(|this, _, window, cx| this.pick_cloud(window, cx)))
        });
        let needs = match picked {
            Some(ModelChoice::Hosted) => Some(self.cloud_needs(cx)),
            _ => missing.map(|text| {
                under_cards()
                    .debug_selector(|| "qwen-missing".into())
                    .child(wrapping_line(text, cx.theme().foreground))
            }),
        };
        v_flex()
            .w_full()
            .max_w(px(WIDEST))
            .mt(px(22.0))
            .gap(px(12.0))
            .child(
                h_flex()
                    .w_full()
                    .items_stretch()
                    .gap(px(12.0))
                    .child(card(QWEN, picked, use_qwen, cx))
                    .child(card(DEEPSEEK, picked, use_deepseek, cx)),
            )
            .children(needs)
            .into_any_element()
    }

    /// The key, unless one is stored already, and the one click after which documents are sent.
    fn cloud_needs(&self, cx: &mut Context<Self>) -> Div {
        let key = self.onboarding.key.read(cx);
        let problem = key.problem().map(str::to_string);
        let input = (!key.is_stored()).then(|| {
            div().debug_selector(|| "nebius-key".into()).flex_1().child(
                Input::new(&key.input)
                    .aria_label("Nebius API key")
                    .bg(color(&tokens().colors.background))
                    .min_h(px(CONTROL)),
            )
        });
        let agree = dark_button("agree-and-send", cx)
            .h(px(CONTROL))
            .px(px(15.0))
            .label("Agree and send my documents")
            .disabled(key.is_busy())
            .on_click(cx.listener(|this, _, window, cx| this.agree_to_cloud(window, cx)));
        under_cards()
            .debug_selector(|| "cloud-needs".into())
            .gap_2()
            .child(h_flex().w_full().gap_2().children(input).child(agree))
            .children(problem.map(|text| wrapping_line(text, cx.theme().danger)))
    }

    /// In a fixed place over the step's number, whatever scrolls above it.
    pub(super) fn not_now(&self, cx: &mut Context<Self>) -> Div {
        let look = bar_button_look(cx).foreground(cx.theme().muted_foreground);
        h_flex().flex_shrink_0().w_full().justify_center().child(
            Button::new("ai-later")
                .custom(look)
                .h(px(34.0))
                .px(px(10.0))
                .mb(px(10.0))
                .label("Not now")
                .on_click(cx.listener(|this, _, window, cx| this.choose_later(window, cx))),
        )
    }
}

fn card(
    card: Card,
    picked: Option<ModelChoice>,
    button: Option<Button>,
    cx: &Context<Workspace>,
) -> Div {
    let colors = &tokens().colors;
    let accent = color(&colors.accent);
    let muted = cx.theme().muted_foreground;
    let recommended = card.recommended.then(|| {
        div()
            .ml_auto()
            .px_2()
            .py(px(1.0))
            .rounded(px(6.0))
            .bg(accent.opacity(0.1))
            .text_color(accent)
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .child("Recommended")
    });
    let tags = card.tags.iter().map(|tag| {
        div()
            .px_2()
            .py(px(1.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(color(&colors.tag_border))
            .bg(color(&colors.tag_fill))
            .text_size(px(13.0))
            .child(*tag)
    });
    v_flex()
        .flex_1()
        .min_w_0()
        .px(px(18.0))
        .py(px(16.0))
        .bg(color(&colors.background))
        .border_1()
        .border_color(color(&colors.tag_border))
        .rounded(px(12.0))
        // A second line around the border, so nothing in the card moves.
        .when(picked == Some(card.model), |card| {
            card.border_color(accent).shadow(vec![BoxShadow {
                color: accent,
                offset: point(px(0.0), px(0.0)),
                blur_radius: px(0.0),
                spread_radius: px(1.0),
                inset: false,
            }])
        })
        .child(
            h_flex()
                .w_full()
                .h(px(20.0))
                .gap(px(7.0))
                .text_size(px(13.0))
                .text_color(muted)
                .child(Icon::new(card.icon).size(px(15.0)))
                .child(card.place)
                .children(recommended),
        )
        .child(
            div()
                .mt(px(7.0))
                .mb(px(9.0))
                .text_size(px(18.0))
                .font_weight(FontWeight::SEMIBOLD)
                .child(card.name),
        )
        .child(h_flex().gap(px(6.0)).mb(px(10.0)).children(tags))
        .child(div().text_color(muted).child(card.documents))
        // Its place stays, so the card keeps its height without the button.
        .child(
            h_flex()
                .mt(px(14.0))
                .h(px(CONTROL))
                .children(button.map(|button| button.h(px(CONTROL)).px(px(15.0)))),
        )
}

/// The white box under the cards.
fn under_cards() -> Div {
    let colors = &tokens().colors;
    v_flex()
        .w_full()
        .px(px(18.0))
        .py(px(15.0))
        .bg(color(&colors.background))
        .border_1()
        .border_color(color(&colors.tag_border))
        .rounded(px(12.0))
}
