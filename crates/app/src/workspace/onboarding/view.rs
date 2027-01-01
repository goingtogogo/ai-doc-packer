//! Drawing the steps: the drawing, a title, one line and what to do, over the step's number.

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, TitleBar, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Div, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px, relative,
};

use super::drawing::drawing;
use crate::keymap::{AddFolder, ToggleFullScreen};
use crate::settings::OnboardingStep;
use crate::theme::{color, tokens};
use crate::ui::{bar_button_look, dark_button};
use crate::workspace::Workspace;
use crate::workspace::view::{background, cancel_button, footer_text, job_text, working_label};

/// The height of the buttons and the text boxes.
pub(super) const CONTROL: f32 = 38.0;
pub(super) const WIDEST: f32 = 672.0;

const NEXT: [(AssetIcon, &str); 3] = [
    (
        AssetIcon::ScanSearch,
        "Each file is read and labelled: passport, payslip, bank statement.",
    ),
    (
        AssetIcon::ShieldCheck,
        "You pick a pack. Dates and names are checked for you.",
    ),
    (
        AssetIcon::Box,
        "You decide what goes in, then copy it or save one PDF.",
    ),
];

impl Workspace {
    /// Fills the window. Only the keys and menu items that work here have an action, so macOS
    /// greys out the others.
    pub(in crate::workspace) fn render_onboarding(
        &mut self,
        step: OnboardingStep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let (number, title, line, controls) = match step {
            OnboardingStep::Folder => (
                1,
                "Your documents, ready when you need them.",
                "Add the folder where you keep them. Your originals stay where they are.",
                self.folder_controls(cx),
            ),
            OnboardingStep::Name => (
                2,
                "What name is on your documents?",
                "Each document is checked against it, so nobody else's ends up in your pack.",
                self.name_controls(cx),
            ),
            OnboardingStep::Ai => (
                3,
                "Choose how Doc Packer thinks",
                "It reads your documents to label them and find the right ones. You can change this later.",
                self.ai_controls(window, cx),
            ),
        };
        let name = match step {
            OnboardingStep::Folder => SharedString::default(),
            OnboardingStep::Name | OnboardingStep::Ai => self.onboarding.name.read(cx).value(),
        };
        let muted = cx.theme().muted_foreground;
        let content = v_flex()
            .w_full()
            .items_center()
            .px(px(14.0))
            .pt(px(16.0))
            .child(drawing(step, self.onboarding.came_from, name))
            .child(
                div()
                    .mt(px(26.0))
                    .text_center()
                    .text_size(px(25.0))
                    .line_height(relative(1.25))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(div().mt_2().text_center().text_color(muted).child(line))
            .child(controls);
        v_flex()
            .size_full()
            .relative()
            .track_focus(&self.onboarding.focus)
            .children(background(window, cx))
            .on_action(|_: &ToggleFullScreen, window, _| window.toggle_fullscreen())
            .when(step == OnboardingStep::Folder, |root| {
                root.on_action(cx.listener(|this, _: &AddFolder, _, cx| this.add_folder(cx)))
            })
            .child(self.onboarding_bar(step, cx))
            .child(
                div()
                    .id("onboarding")
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.onboarding.scroll)
                    .child(content),
            )
            .children((step == OnboardingStep::Ai).then(|| self.not_now(cx)))
            .child(
                h_flex()
                    .debug_selector(|| "onboarding-step".into())
                    .flex_shrink_0()
                    .w_full()
                    .h(px(30.0))
                    .mb(px(6.0))
                    .justify_center()
                    .text_size(px(13.0))
                    .text_color(muted)
                    .child(format!("Step {number} of 3")),
            )
    }

    /// The traffic lights, and the way back from every step but the first.
    fn onboarding_bar(&self, step: OnboardingStep, cx: &mut Context<Self>) -> TitleBar {
        let back = (step != OnboardingStep::Folder).then(|| {
            Button::new("onboarding-back")
                .custom(bar_button_look(cx))
                .icon(Icon::new(IconName::ChevronLeft).size(px(18.0)))
                .accessibility_label("Back")
                .tooltip("Back")
                .ml(px(10.0))
                .on_click(cx.listener(move |this, _, window, cx| match step {
                    OnboardingStep::Ai => this.back_from_ai(window, cx),
                    _ => this.back_to_folder(cx),
                }))
        });
        TitleBar::new()
            .h(px(tokens().layout.top_bar_height))
            .bg(gpui_kit::transparent_black())
            .border_b_0()
            .children(back)
    }

    /// The button, or the progress in its place while the folder is read.
    fn folder_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let library = self.library.read(cx);
        let action = match library.job().filter(|job| job.shows_progress()) {
            Some(job) => h_flex()
                .gap_3()
                .child(working_label(job_text(job, false)).flex_none())
                .children((!job.stop_requested()).then(|| cancel_button(self.library.clone())))
                .into_any_element(),
            None => dark_button("choose-folder", cx)
                .h(px(CONTROL))
                .px(px(20.0))
                .label("Choose a folder")
                .on_click(cx.listener(|this, _, _, cx| this.add_folder(cx)))
                .into_any_element(),
        };
        // Why a folder was not added, in the space under the button, so nothing moves.
        let message = h_flex()
            .h(px(54.0))
            .max_w_full()
            .text_color(cx.theme().muted_foreground)
            .child(footer_text(library.footer()).flex_none().max_w_full());
        v_flex()
            .w_full()
            .items_center()
            .mt(px(22.0))
            .child(h_flex().h(px(CONTROL)).child(action))
            .child(message)
            .child(what_happens_next(cx))
            .into_any_element()
    }

    fn name_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .mt(px(22.0))
            .gap_2()
            .child(
                div()
                    .debug_selector(|| "your-name".into())
                    .w(px(260.0))
                    .child(
                        Input::new(&self.onboarding.name)
                            .aria_label("Your name")
                            .bg(color(&tokens().colors.background))
                            .min_h(px(CONTROL)),
                    ),
            )
            .child(
                dark_button("onboarding-continue", cx)
                    .h(px(CONTROL))
                    .px(px(15.0))
                    .label("Continue")
                    .on_click(cx.listener(|this, _, window, cx| this.finish_name_step(window, cx))),
            )
            .into_any_element()
    }
}

fn what_happens_next(cx: &Context<Workspace>) -> impl IntoElement {
    let points = NEXT.into_iter().map(|(icon, text)| {
        v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(9.0))
            .child(
                Icon::new(icon)
                    .size_5()
                    .text_color(color(&tokens().colors.accent)),
            )
            .child(
                div()
                    .w_full()
                    .text_color(cx.theme().muted_foreground)
                    .child(text),
            )
    });
    v_flex()
        .debug_selector(|| "what-happens-next".into())
        .w_full()
        .max_w(px(WIDEST))
        .pb_4()
        .gap(px(14.0))
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child("What happens next"),
        )
        .child(
            h_flex()
                .w_full()
                .items_start()
                .gap(px(28.0))
                .children(points),
        )
}
