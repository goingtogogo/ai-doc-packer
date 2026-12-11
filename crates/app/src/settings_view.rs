//! The Settings view (⌘,): owner name and aliases, and the added folders.

use std::path::PathBuf;

use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Disableable as _, h_flex, v_flex};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, Window, div,
};

use crate::library::Library;
use crate::rows::short_folder;
use crate::settings::parse_aliases;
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
    aliases_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl SettingsView {
    pub fn new(library: Entity<Library>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = library.read(cx).settings();
        let owner_name = settings.owner_name.clone();
        let aliases = settings.owner_aliases.join(", ");
        let owner_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Your name as on your documents")
                .default_value(owner_name)
        });
        let aliases_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Other spellings, separated by commas")
                .default_value(aliases)
        });
        // The folder list and its Remove buttons follow the library.
        let subscriptions = vec![cx.observe(&library, |_, _, cx| cx.notify())];
        Self {
            library,
            owner_input,
            aliases_input,
            _subscriptions: subscriptions,
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let name = self.owner_input.read(cx).value().trim().to_string();
        let aliases = parse_aliases(&self.aliases_input.read(cx).value());
        self.library
            .update(cx, |library, cx| library.save_owner(name, aliases, cx));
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
            .p_4()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .child(div().text_lg().child("Settings"))
                    .child(
                        Button::new("close-settings")
                            .label("Done")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Close))),
                    ),
            )
            .child("Owner name")
            .child(Input::new(&self.owner_input))
            .child("Aliases")
            .child(Input::new(&self.aliases_input))
            .child(
                h_flex().gap_2().child(
                    Button::new("save-settings")
                        .label("Save")
                        .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                ),
            )
            .child(hint(
                "The API key is read from macOS Keychain; it is not set here.",
                cx,
            ))
            .child(div().pt_2().child("Folders"))
            .child(self.render_folders(cx))
            .child(hint("Esc or ⌘, closes Settings.", cx))
    }
}
