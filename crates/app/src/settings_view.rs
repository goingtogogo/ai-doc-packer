//! The Settings view (⌘,): owner name, the AI model, the API key, the added folders, and the
//! background.

use std::path::PathBuf;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, Subscription,
    Window, div, img, px,
};

use crate::assets::APP_ICON;
use crate::key_field::{KeyField, KeySaved};
use crate::library::Library;
use crate::local_model::what_is_missing;
use crate::rows::short_folder;
use crate::settings::ModelChoice;
use crate::theme::{Appearance, color, to_percent, tokens};
use crate::ui::{hint, wrapping_line};

/// In the order Settings shows them: the choice, its element id, its name and what it means.
const MODELS: [(ModelChoice, &str, &str, &str); 2] = [
    (
        ModelChoice::ThisMac,
        "model-this-mac",
        "On this Mac",
        "Private: your documents never leave your Mac. Takes longer to answer.",
    ),
    (
        ModelChoice::Hosted,
        "model-hosted",
        "Cloud",
        "Faster: your documents are sent to Nebius to be read. Needs an API key.",
    ),
];

pub enum SettingsEvent {
    /// The root checks that nothing runs first.
    ModelChosen(ModelChoice),
    /// The root checks that no agent run uses the index first.
    RemoveFolder(PathBuf),
    /// Done: the root hands the keyboard back to the list.
    Close,
    /// A new key is in Keychain: the root classifies the files still unlabelled.
    KeySaved,
}

pub struct SettingsView {
    library: Entity<Library>,
    owner_input: Entity<InputState>,
    /// The saved name the box was last set to; the box may hold a newer one, not saved yet.
    loaded_owner: String,
    colour_slider: Entity<SliderState>,
    grain_slider: Entity<SliderState>,
    pub(crate) key: Entity<KeyField>,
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
                .default_value(owner_name.clone())
        });
        let key = cx.new(|cx| KeyField::new("Paste a new API key", window, cx));
        let appearance = *cx.global::<Appearance>();
        let colour_slider = cx.new(|_| percent_slider(appearance.colour));
        let grain_slider = cx.new(|_| percent_slider(appearance.grain));
        let subscriptions = vec![
            // The folder list and its Remove buttons follow the library.
            cx.observe(&library, |_, _, cx| cx.notify()),
            cx.observe(&key, |_, _, cx| cx.notify()),
            cx.subscribe(&key, |_, _, _: &KeySaved, cx| {
                cx.emit(SettingsEvent::KeySaved)
            }),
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
        let view = Self {
            library,
            owner_input,
            loaded_owner: owner_name,
            colour_slider,
            grain_slider,
            key,
            _subscriptions: subscriptions,
        };
        view.check_key(cx);
        view
    }

    pub fn check_key(&self, cx: &mut Context<Self>) {
        self.key.update(cx, |key, cx| key.check(cx));
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let name = self.owner_input.read(cx).value().trim().to_string();
        self.loaded_owner = name.clone();
        self.library
            .update(cx, |library, cx| library.save_owner(name, cx));
    }

    /// Shows the saved owner name in the field if it was saved elsewhere since. Otherwise what
    /// the user typed and did not save stays.
    pub fn reload_owner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.library.read(cx).settings().owner_name.clone();
        if name == self.loaded_owner {
            return;
        }
        self.loaded_owner = name.clone();
        self.owner_input
            .update(cx, |input, cx| input.set_value(name, window, cx));
    }

    /// A text box here has the keyboard and holds something not saved yet.
    pub fn is_typing(&self, window: &Window, cx: &App) -> bool {
        let owner = self.owner_input.read(cx);
        let new_name = owner.value().trim() != self.loaded_owner;
        (new_name && owner.focus_handle(cx).is_focused(window))
            || self.key.read(cx).is_typing(window, cx)
    }

    #[cfg(test)]
    pub fn typed_owner(&self, cx: &App) -> String {
        self.owner_input.read(cx).value().to_string()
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
                section(AssetIcon::User, "Owner name").child(
                    h_flex()
                        .gap_2()
                        .child(div().debug_selector(|| "owner-name".into()).flex_1().child(
                            Input::new(&self.owner_input).bg(color(&tokens().colors.background)),
                        ))
                        .child(
                            Button::new("save-settings")
                                .label("Save")
                                .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                        ),
                ),
            )
            .child(self.render_model(cx))
            // The model on this Mac needs no key.
            .children((self.model(cx) == Some(ModelChoice::Hosted)).then(|| self.render_key(cx)))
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

impl SettingsView {
    fn model(&self, cx: &App) -> Option<ModelChoice> {
        self.library.read(cx).settings().chosen_model()
    }

    /// Who reads the documents. A click while the app is busy changes nothing, and the footer
    /// says why.
    fn render_model(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let chosen = self.model(cx);
        let group =
            RadioGroup::vertical("model")
                .selected_index(MODELS.iter().position(|(model, ..)| Some(*model) == chosen))
                .children(MODELS.map(|(_, id, name, meaning)| {
                    Radio::new(id).label(name).child(hint(meaning, cx))
                }))
                .on_change(cx.listener(|_, index: &usize, _, cx| {
                    if let Some((model, ..)) = MODELS.get(*index) {
                        cx.emit(SettingsEvent::ModelChosen(*model));
                    }
                }));
        let missing = (chosen == Some(ModelChoice::ThisMac))
            .then(what_is_missing)
            .flatten();
        section(AssetIcon::Sparkles, "AI")
            .child(group)
            .children(missing.map(|text| wrapping_line(text, cx.theme().danger).text_sm()))
            .child(hint("Switching starts a new chat.", cx))
    }

    /// The API key row: a masked field, Save and Remove, and whether a key is stored.
    fn render_key(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let key = self.key.read(cx);
        let (input, state, busy) = (key.input.clone(), key.text(), key.is_busy());
        section(AssetIcon::KeyRound, "API key")
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .debug_selector(|| "api-key".into())
                            .flex_1()
                            .child(Input::new(&input).bg(color(&tokens().colors.background))),
                    )
                    .child(
                        Button::new("save-key")
                            .label("Save")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.key.update(cx, |key, cx| key.save(window, cx))
                            })),
                    )
                    .child(
                        Button::new("remove-key")
                            .label("Remove")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.key.update(cx, |key, cx| key.remove(cx))
                            })),
                    ),
            )
            .child(hint(state, cx))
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
