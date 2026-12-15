//! The Settings view (⌘,): owner name, the added folders, and the background.

use std::path::PathBuf;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::{Disableable as _, Icon, h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, FontWeight, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Window, div, img, px,
};

use crate::assets::APP_ICON;
use crate::library::Library;
use crate::rows::short_folder;
use crate::theme::{Appearance, color, to_percent, tokens};
use crate::ui::hint;

pub enum SettingsEvent {
    /// The root checks that no agent run uses the index first.
    RemoveFolder(PathBuf),
    /// Done: the root hands the keyboard back to the list.
    Close,
}

pub struct SettingsView {
    library: Entity<Library>,
    owner_input: Entity<InputState>,
    colour_slider: Entity<SliderState>,
    grain_slider: Entity<SliderState>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl SettingsView {
    pub fn new(library: Entity<Library>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = library.read(cx).settings();
        let owner_name = settings.owner_name.clone();
        let owner_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Your name as on your documents")
                .default_value(owner_name)
        });
        let appearance = *cx.global::<Appearance>();
        let colour_slider = cx.new(|_| percent_slider(appearance.colour));
        let grain_slider = cx.new(|_| percent_slider(appearance.grain));
        let subscriptions = vec![
            // The folder list and its Remove buttons follow the library.
            cx.observe(&library, |_, _, cx| cx.notify()),
            // Each move redraws the window; letting go saves, so a drag writes the file once.
            cx.subscribe(
                &colour_slider,
                |this, _, event: &SliderEvent, cx| match event {
                    SliderEvent::Change(value) => {
                        set_appearance(cx, |appearance| appearance.colour = value.start())
                    }
                    SliderEvent::Release(_) => this.save_background(cx),
                },
            ),
            cx.subscribe(
                &grain_slider,
                |this, _, event: &SliderEvent, cx| match event {
                    SliderEvent::Change(value) => {
                        set_appearance(cx, |appearance| appearance.grain = value.start())
                    }
                    SliderEvent::Release(_) => this.save_background(cx),
                },
            ),
        ];
        Self {
            library,
            owner_input,
            colour_slider,
            grain_slider,
            _subscriptions: subscriptions,
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let name = self.owner_input.read(cx).value().trim().to_string();
        self.library
            .update(cx, |library, cx| library.save_owner(name, cx));
    }

    /// Shows the saved owner name in the field.
    pub fn reload_owner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.library.read(cx).settings().owner_name.clone();
        self.owner_input
            .update(cx, |input, cx| input.set_value(name, window, cx));
    }

    fn save_background(&mut self, cx: &mut Context<Self>) {
        let appearance = *cx.global::<Appearance>();
        self.library.update(cx, |library, cx| {
            library.save_background(
                to_percent(appearance.colour),
                to_percent(appearance.grain),
                cx,
            )
        });
    }

    /// The added folders, each with Remove. Remove is off while a run is going, because
    /// only one run happens at a time.
    fn render_folders(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let library = self.library.read(cx);
        if library.settings().folders.is_empty() {
            return v_flex().child(hint("No folders yet. Press ⌘O to add one.", cx));
        }
        let busy = library.is_indexing();
        let mut list = v_flex().gap_1();
        for (ix, folder) in library.settings().folders.iter().enumerate() {
            let target = folder.clone();
            list = list.child(
                h_flex()
                    .gap_2()
                    .text_sm()
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .child(short_folder(folder, library.home())),
                    )
                    .child(
                        Button::new(("remove-folder", ix))
                            .label("Remove")
                            .disabled(busy)
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(SettingsEvent::RemoveFolder(target.clone()))
                            })),
                    ),
            );
        }
        list
    }
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .px(px(tokens().layout.chat_padding_x))
            .pb_4()
            .gap_5()
            // As tall as the file card's header row (borders, padding, one line), so the
            // title sits level with "Name".
            .child(
                h_flex()
                    .h(px(2.0 * (1.0 + 8.0) + tokens().layout.line_height))
                    .justify_between()
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Settings"),
                    )
                    .child(
                        Button::new("close-settings")
                            .label("Done")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Close))),
                    ),
            )
            .child(
                section(AssetIcon::User, "Owner name")
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div().flex_1().child(
                                    Input::new(&self.owner_input)
                                        .bg(color(&tokens().colors.background)),
                                ),
                            )
                            .child(
                                Button::new("save-settings")
                                    .label("Save")
                                    .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                            ),
                    )
                    .child(hint(
                        "The API key is read from macOS Keychain; it is not set here.",
                        cx,
                    )),
            )
            .child(section(AssetIcon::Folder, "Folders").child(self.render_folders(cx)))
            .child(
                section(AssetIcon::Palette, "Background")
                    .child(labelled_slider("Colour", &self.colour_slider))
                    .child(labelled_slider("Grain", &self.grain_slider)),
            )
            .child(div().flex_1())
            .child(hint("Esc or ⌘, closes Settings.", cx))
            .child(about(cx))
    }
}

/// A titled group: its heading, then whatever it holds, close together.
fn section(icon: AssetIcon, title: &'static str) -> gpui_kit::Div {
    v_flex().gap_2().child(
        h_flex()
            .gap_2()
            .font_weight(FontWeight(tokens().font.heading_weight))
            .child(Icon::new(icon).size_4())
            .child(title),
    )
}

/// The logo, the app's name and its version, at the foot of Settings.
fn about(cx: &App) -> impl IntoElement {
    h_flex().gap_3().child(img(APP_ICON).size_10()).child(
        v_flex()
            .child(
                div()
                    .font_weight(FontWeight(tokens().font.heading_weight))
                    .child(crate::APP_NAME),
            )
            .child(hint(concat!("Version ", env!("CARGO_PKG_VERSION")), cx)),
    )
}

/// A 0 to 1 slider, as the background's colour and grain are.
fn percent_slider(value: f32) -> SliderState {
    SliderState::new()
        .min(0.0)
        .max(1.0)
        .step(0.01)
        .default_value(value)
}

fn labelled_slider(label: &'static str, slider: &Entity<SliderState>) -> impl IntoElement {
    h_flex()
        .gap_3()
        .text_sm()
        .child(div().w_16().child(label))
        .child(div().flex_1().child(Slider::new(slider)))
}

/// Changes the background and redraws the window, so a slider shows its effect at once.
fn set_appearance(cx: &mut App, change: impl FnOnce(&mut Appearance)) {
    change(cx.global_mut::<Appearance>());
    cx.refresh_windows();
}
