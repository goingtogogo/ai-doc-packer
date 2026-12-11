//! Every action the app has, and the keys bound to them (spec §6).

use gpui_kit::{App, KeyBinding};

/// Key context of the file list: ↑/↓ and `/` only fire while the list has focus, so
/// typing `/` in a text box still types it.
pub const LIST_CONTEXT: &str = "FileList";

gpui_kit::actions!(
    file_list,
    [SelectNext, SelectPrev, OpenFolder, CloseFolder, FocusFilter]
);
gpui_kit::actions!(
    app,
    [
        AddFolder,
        ToggleSettings,
        CloseSettings,
        FocusAgentInput,
        ApplyPlan,
        UndoApply
    ]
);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("down", SelectNext, Some(LIST_CONTEXT)),
        KeyBinding::new("up", SelectPrev, Some(LIST_CONTEXT)),
        KeyBinding::new("right", OpenFolder, Some(LIST_CONTEXT)),
        KeyBinding::new("left", CloseFolder, Some(LIST_CONTEXT)),
        KeyBinding::new("/", FocusFilter, Some(LIST_CONTEXT)),
        // No context: these work whatever has focus (spec §6).
        KeyBinding::new("cmd-k", FocusAgentInput, None),
        KeyBinding::new("cmd-o", AddFolder, None),
        KeyBinding::new("cmd-,", ToggleSettings, None),
        // A text box keeps ⌘Z for its own undo and turns ⌘↩ into an event the
        // view turns back into `ApplyPlan`, so typing is never interrupted.
        KeyBinding::new("cmd-enter", ApplyPlan, None),
        KeyBinding::new("cmd-z", UndoApply, None),
        // A text box passes Esc on when it has nothing to cancel, so this works
        // while typing in Settings too. With Settings shut it does nothing.
        KeyBinding::new("escape", CloseSettings, None),
    ]);
}
