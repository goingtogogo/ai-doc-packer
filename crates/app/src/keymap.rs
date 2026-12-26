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

/// Key context of the preview, after a click on it. The list's own moving keys work
/// here too, so the user can go on to the next file.
pub const PREVIEW_CONTEXT: &str = "Preview";

/// gpui-kit's own key context around the whole window, so it is there whatever has focus.
const WINDOW_CONTEXT: &str = "Root";

/// Around the preview's buttons, so Space presses the one with the keyboard.
pub const PREVIEW_BUTTONS_CONTEXT: &str = "PreviewButtons";

/// The preview's key context while its search box or a form box has the keyboard, so Space, `/`
/// and ⌘C go to the box, not to the preview or the list.
pub const PREVIEW_TYPING_CONTEXT: &str = "PreviewTyping";

/// Around a form's text box, so Tab goes from box to box.
pub const FORM_BOX_CONTEXT: &str = "FormBox";

gpui_kit::actions!(
    preview,
    [
        CopyText,
        NextBox,
        PreviousBox,
        FindInFile,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        RotateLeft,
        RotateRight,
        Print,
        PageUp,
        PageDown,
        ScrollToTop,
        ScrollToBottom
    ]
);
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
        KeyBinding::new("down", SelectNext, Some(PREVIEW_CONTEXT)),
        KeyBinding::new("up", SelectPrev, Some(PREVIEW_CONTEXT)),
        KeyBinding::new("space", TogglePreview, Some(PREVIEW_CONTEXT)),
        KeyBinding::new("cmd-y", OpenInQuickLook, Some(PREVIEW_CONTEXT)),
        KeyBinding::new("escape", ClosePreview, Some(PREVIEW_CONTEXT)),
        // The text box passes Esc on when it has nothing to clear.
        KeyBinding::new("escape", ClosePreview, Some(PREVIEW_TYPING_CONTEXT)),
        KeyBinding::new("cmd-c", CopyText, Some(PREVIEW_CONTEXT)),
        // As deep as the text box's own Tab, and bound later, so these win.
        KeyBinding::new("tab", NextBox, Some("FormBox > Input")),
        KeyBinding::new("shift-tab", PreviousBox, Some("FormBox > Input")),
        KeyBinding::new("pageup", PageUp, Some(PREVIEW_CONTEXT)),
        KeyBinding::new("pagedown", PageDown, Some(PREVIEW_CONTEXT)),
        KeyBinding::new("home", ScrollToTop, Some(PREVIEW_CONTEXT)),
        KeyBinding::new("end", ScrollToBottom, Some(PREVIEW_CONTEXT)),
        KeyBinding::new("pageup", PageUp, Some(LIST_CONTEXT)),
        KeyBinding::new("pagedown", PageDown, Some(LIST_CONTEXT)),
        KeyBinding::new("home", ScrollToTop, Some(LIST_CONTEXT)),
        KeyBinding::new("end", ScrollToBottom, Some(LIST_CONTEXT)),
        // No context: these work whatever has focus (spec §6). With the preview shut the
        // first eight do nothing. ⌘= is ⌘+ without Shift.
        KeyBinding::new("cmd-=", ZoomIn, None),
        KeyBinding::new("cmd-+", ZoomIn, None),
        KeyBinding::new("cmd--", ZoomOut, None),
        KeyBinding::new("cmd-0", ZoomReset, None),
        KeyBinding::new("cmd-l", RotateLeft, None),
        KeyBinding::new("cmd-r", RotateRight, None),
        KeyBinding::new("cmd-f", FindInFile, None),
        KeyBinding::new("cmd-p", Print, None),
        KeyBinding::new("cmd-k", FocusAgentInput, None),
        KeyBinding::new("cmd-o", AddFolder, None),
        KeyBinding::new("cmd-n", NewChat, None),
        KeyBinding::new("cmd-,", ToggleSettings, None),
        KeyBinding::new("cmd-enter", ApplyPlan, None),
        // With no context, GPUI would run these two before a text box's own undo, and before
        // the preview's and the rename's Esc. ⌘Z undoes the newest Apply, move, rename or copy.
        KeyBinding::new("cmd-z", UndoApply, Some(WINDOW_CONTEXT)),
        KeyBinding::new("escape", CloseSettings, Some(WINDOW_CONTEXT)),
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

    /// What `key` does first with the keyboard in `context`, and what it is passed on to.
    fn actions(key: &'static str, context: &str) -> Vec<&'static str> {
        let contexts = [WINDOW_CONTEXT, context].map(|name| KeyContext::parse(name).unwrap());
        let key = Keystroke::parse(key).unwrap();
        let (found, _) = Keymap::new(bindings()).bindings_for_input(&[key], &contexts);
        found
            .iter()
            .map(|binding| binding.action().name())
            .collect()
    }

    #[test]
    fn esc_closes_the_preview_or_the_rename_before_settings() {
        for context in [LIST_CONTEXT, PREVIEW_CONTEXT, PREVIEW_TYPING_CONTEXT] {
            assert_eq!(
                actions("escape", context),
                ["file_list::ClosePreview", "app::CloseSettings"]
            );
        }
        assert_eq!(
            actions("escape", RENAMING_CONTEXT),
            ["file_list::CancelRename", "app::CloseSettings"]
        );
        assert_eq!(actions("escape", "Input"), ["app::CloseSettings"]);
    }

    #[test]
    fn the_list_and_the_preview_share_the_moving_and_scrolling_keys() {
        for key in [
            "up", "down", "space", "cmd-y", "pageup", "pagedown", "home", "end",
        ] {
            assert_eq!(actions(key, LIST_CONTEXT).len(), 1, "{key}");
            assert_eq!(actions(key, PREVIEW_CONTEXT), actions(key, LIST_CONTEXT));
            assert!(
                actions(key, "Input").is_empty(),
                "{key} must type in a text box"
            );
        }
    }

    #[test]
    fn cmd_z_in_a_text_box_is_for_the_box_first() {
        let contexts = [WINDOW_CONTEXT, "Input"].map(|name| KeyContext::parse(name).unwrap());
        // As the app starts: the text box's own keys first, then ours.
        let own = KeyBinding::new("cmd-z", CopyText, Some("Input"));
        let keymap = Keymap::new([vec![own], bindings()].concat());
        let (found, _) =
            keymap.bindings_for_input(&[Keystroke::parse("cmd-z").unwrap()], &contexts);
        assert_eq!(found[0].action().name(), "preview::CopyText");
        for context in [LIST_CONTEXT, PREVIEW_CONTEXT] {
            assert_eq!(actions("cmd-z", context), ["app::UndoApply"]);
        }
    }

    #[test]
    fn cmd_c_copies_text_on_the_page_and_files_in_the_list() {
        assert_eq!(actions("cmd-c", LIST_CONTEXT), ["file_list::CopyFiles"]);
        assert_eq!(actions("cmd-c", PREVIEW_CONTEXT), ["preview::CopyText"]);
        assert!(actions("cmd-c", PREVIEW_TYPING_CONTEXT).is_empty());
    }

    fn item_names(menu: &Menu) -> Vec<String> {
        menu.items
            .iter()
            .filter_map(|item| match item {
                MenuItem::Action { name, .. } => Some(name.to_string()),
                _ => None,
            })
            .collect()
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
