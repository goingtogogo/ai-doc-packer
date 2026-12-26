//! Every action the app has, and the keys bound to them (spec §6).

use gpui_kit::{App, KeyBinding, Menu, MenuItem, NoAction};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSEventType};

/// Key context of the file list: ↑/↓ and `/` only fire while the list has focus, so
/// typing `/` in a text box still types it.
pub const LIST_CONTEXT: &str = "FileList";
/// The list's key context while a name is being edited, so Space, `/`, ⌘C and the
/// arrows go to the text box, not to the list.
pub const RENAMING_CONTEXT: &str = "FileListRenaming";

/// Around the preview's buttons, so Space presses the one with the keyboard.
pub const PREVIEW_BUTTONS_CONTEXT: &str = "PreviewButtons";

gpui_kit::actions!(
    file_list,
    [
        SelectNext,
        SelectPrev,
        GrowDown,
        GrowUp,
        SelectAll,
        OpenFolder,
        CloseFolder,
        FocusFilter,
        TogglePreview,
        ClosePreview,
        OpenInQuickLook,
        CopyFiles,
        CutFiles,
        PasteFiles,
        RenameFile,
        CancelRename,
        AddToChat,
        RevealInFinder,
        CopyPath
    ]
);
gpui_kit::actions!(
    app,
    [
        AddFolder,
        NewChat,
        ToggleSettings,
        CloseSettings,
        FocusAgentInput,
        ApplyPlan,
        UndoApply,
        Quit,
        ToggleFullScreen
    ]
);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}

fn bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("down", SelectNext, Some(LIST_CONTEXT)),
        KeyBinding::new("up", SelectPrev, Some(LIST_CONTEXT)),
        KeyBinding::new("shift-down", GrowDown, Some(LIST_CONTEXT)),
        KeyBinding::new("shift-up", GrowUp, Some(LIST_CONTEXT)),
        KeyBinding::new("cmd-a", SelectAll, Some(LIST_CONTEXT)),
        KeyBinding::new("right", OpenFolder, Some(LIST_CONTEXT)),
        KeyBinding::new("left", CloseFolder, Some(LIST_CONTEXT)),
        KeyBinding::new("/", FocusFilter, Some(LIST_CONTEXT)),
        KeyBinding::new("space", TogglePreview, Some(LIST_CONTEXT)),
        KeyBinding::new("space", NoAction, Some(PREVIEW_BUTTONS_CONTEXT)),
        // Finder's key for it.
        KeyBinding::new("cmd-y", OpenInQuickLook, Some(LIST_CONTEXT)),
        // Wins over the Esc below while the list has focus; with no preview open it
        // passes the key on, so Esc still shuts Settings.
        KeyBinding::new("escape", ClosePreview, Some(LIST_CONTEXT)),
        // The user's own file changes (ADR 0009); never the agent's.
        KeyBinding::new("cmd-c", CopyFiles, Some(LIST_CONTEXT)),
        KeyBinding::new("cmd-x", CutFiles, Some(LIST_CONTEXT)),
        KeyBinding::new("cmd-v", PasteFiles, Some(LIST_CONTEXT)),
        KeyBinding::new("enter", RenameFile, Some(LIST_CONTEXT)),
        // Zed's keys for the same items in its file tree.
        KeyBinding::new("alt-cmd-r", RevealInFinder, Some(LIST_CONTEXT)),
        KeyBinding::new("alt-cmd-c", CopyPath, Some(LIST_CONTEXT)),
        // The text box passes Esc on when it has nothing to clear.
        KeyBinding::new("escape", CancelRename, Some(RENAMING_CONTEXT)),
        // No context: these work whatever has focus (spec §6).
        KeyBinding::new("cmd-k", FocusAgentInput, None),
        KeyBinding::new("cmd-o", AddFolder, None),
        KeyBinding::new("cmd-n", NewChat, None),
        KeyBinding::new("cmd-,", ToggleSettings, None),
        // ⌘Z undoes the newest Apply, move, rename or copy. A text box keeps ⌘Z for its
        // own undo and turns ⌘↩ into an event the view turns back into `ApplyPlan`.
        KeyBinding::new("cmd-enter", ApplyPlan, None),
        KeyBinding::new("cmd-z", UndoApply, None),
        // "Root" is gpui-kit's context around the whole window. With no context, GPUI would
        // run this before the preview's and the rename's Esc.
        KeyBinding::new("escape", CloseSettings, Some("Root")),
        // The standard Mac keys; they also show next to their menu items.
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, None),
    ]
}

/// The key being handled is held down. GPUI doesn't tell an action, so this asks macOS.
pub fn is_key_repeat() -> bool {
    let event = MainThreadMarker::new()
        .and_then(|main| NSApplication::sharedApplication(main).currentEvent());
    event.is_some_and(|event| event.r#type() == NSEventType::KeyDown && event.isARepeat())
}

/// The menu bar. A Mac app needs one: Quit and leaving full screen live there, and
/// without it a full-screen window has no way out.
pub fn menus() -> Vec<Menu> {
    vec![
        Menu::new(crate::APP_NAME).items([
            MenuItem::action("Settings…", ToggleSettings),
            MenuItem::separator(),
            MenuItem::action("Quit", Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("New Chat", NewChat),
            MenuItem::action("Add Folder…", AddFolder),
            MenuItem::separator(),
            MenuItem::action("Settings…", ToggleSettings),
        ]),
        Menu::new("Window").items([MenuItem::action("Toggle Full Screen", ToggleFullScreen)]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    use gpui_kit::{KeyContext, Keymap, Keystroke};

    fn item_names(menu: &Menu) -> Vec<String> {
        menu.items
            .iter()
            .filter_map(|item| match item {
                MenuItem::Action { name, .. } => Some(name.to_string()),
                _ => None,
            })
            .collect()
    }

    /// The names of the actions Esc runs, in order, until one takes the key.
    fn on_escape(contexts: &[&str]) -> Vec<&'static str> {
        let contexts: Vec<KeyContext> = contexts
            .iter()
            .map(|name| KeyContext::parse(name).unwrap())
            .collect();
        let escape = Keystroke::parse("escape").unwrap();
        let (keys, _) = Keymap::new(bindings()).bindings_for_input(&[escape], &contexts);
        keys.iter().map(|key| key.action().name()).collect()
    }

    #[test]
    fn esc_cancels_a_rename_or_closes_the_preview_before_it_shuts_settings() {
        assert_eq!(
            on_escape(&["Root", LIST_CONTEXT]),
            ["file_list::ClosePreview", "app::CloseSettings"]
        );
        assert_eq!(
            on_escape(&["Root", RENAMING_CONTEXT, "Input"]),
            ["file_list::CancelRename", "app::CloseSettings"]
        );
    }

    #[test]
    fn the_app_menu_carries_the_app_name() {
        assert_eq!(menus()[0].name, "doc packer");
    }

    #[test]
    fn the_menus_hold_quit_and_a_way_out_of_full_screen() {
        let names: Vec<String> = menus().iter().flat_map(item_names).collect();
        assert!(names.contains(&"Quit".to_string()), "{names:?}");
        assert!(
            names.contains(&"Toggle Full Screen".to_string()),
            "{names:?}"
        );
    }

    #[test]
    fn the_file_menu_starts_a_chat_adds_a_folder_and_opens_settings() {
        let file = menus()
            .into_iter()
            .find(|menu| menu.name == "File")
            .unwrap();
        assert_eq!(item_names(&file), ["New Chat", "Add Folder…", "Settings…"]);
    }
}
