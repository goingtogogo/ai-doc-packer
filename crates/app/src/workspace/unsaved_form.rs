//! Saving a filled copy of a form, and the question before the user leaves one with values
//! that are not saved (ADR 0010).

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::{App, AppContext as _, Context, PromptButton, PromptLevel, Window};

use crate::keymap::Quit;
use crate::preview::form::Values;
use crate::user_actions::FileAction;
use crate::workspace::Workspace;

/// What the user was about to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leave {
    /// The list has another file selected, or none.
    File,
    Close,
    /// Closing the window quits too.
    Quit,
}

/// A filled copy on its way to the disk.
pub struct Saving {
    values: Arc<Values>,
    /// What to do once it is there.
    then: Option<Leave>,
}

/// How far the question about unsaved values has got.
#[derive(Default)]
pub struct Unsaved {
    asking: bool,
    saving: Option<Saving>,
    /// The list's file when the user chose to stay, so they are not asked again each time the
    /// list is refreshed.
    stayed_from: Option<Option<PathBuf>>,
}

impl Workspace {
    /// Asks before the window closes or the app quits.
    pub(super) fn guard_unsaved_form(window: &mut Window, cx: &mut Context<Self>) {
        let workspace = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            let may_close = workspace.update(cx, |workspace, cx| workspace.may_quit(window, cx));
            may_close.unwrap_or(true)
        });
        let workspace = cx.weak_entity();
        let handle = window.window_handle();
        App::on_action(cx, move |_: &Quit, cx| {
            let unsaved = workspace.read_with(cx, |workspace, cx| workspace.has_unsaved_form(cx));
            if !unsaved.unwrap_or(false) {
                // Without this the listener in `main` never runs, and the app can't quit.
                return cx.propagate();
            }
            cx.stop_propagation();
            let workspace = workspace.clone();
            // The window can't be used while it is handling this very key.
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, cx| {
                    cx.activate(true);
                    window.activate_window();
                    let _ = workspace.update(cx, |workspace, cx| workspace.may_quit(window, cx));
                });
            });
        });
    }

    pub(super) fn has_unsaved_form(&self, cx: &App) -> bool {
        self.preview.read(cx).has_unsaved_values()
    }

    fn may_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let unsaved = self.has_unsaved_form(cx);
        if unsaved {
            self.ask_about_form(Leave::Quit, window, cx);
        }
        !unsaved
    }

    /// The preview shows the list's file, unless that would lose what the user filled in.
    pub(super) fn follow_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let list = self.file_list.read(cx);
        if !self.preview.read(cx).would_leave_form(list) {
            self.unsaved.stayed_from = None;
            let list = self.file_list.clone();
            return self
                .preview
                .update(cx, |preview, cx| preview.follow(&list, cx));
        }
        if self.unsaved.stayed_from != Some(list.picked_path()) {
            self.ask_about_form(Leave::File, window, cx);
        }
    }

    pub(super) fn ask_about_form(
        &mut self,
        leave: Leave,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.unsaved.asking {
            return;
        }
        // It is being saved already: go on after that.
        if let Some(saving) = &mut self.unsaved.saving {
            saving.then = Some(leave);
            return;
        }
        self.unsaved.asking = true;
        let answers = [
            PromptButton::ok("Save a copy"),
            PromptButton::new("Discard"),
            PromptButton::cancel("Cancel"),
        ];
        let answer = window.prompt(
            PromptLevel::Warning,
            "Save a copy of this form?",
            Some("What you filled in is not saved yet. The original file stays as it is."),
            &answers,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let _ = this.update_in(cx, |workspace, window, cx| {
                workspace.unsaved.asking = false;
                match answer {
                    Ok(0) => workspace.save_filled_copy(Some(leave), window, cx),
                    Ok(1) => {
                        workspace
                            .preview
                            .update(cx, |preview, cx| preview.discard_form(cx));
                        workspace.leave_form(leave, window, cx);
                    }
                    _ => workspace.stay_on_form(cx),
                }
            });
        })
        .detach();
    }

    /// Does what the user was about to do. It asks again if they typed more meanwhile.
    fn leave_form(&mut self, leave: Leave, window: &mut Window, cx: &mut Context<Self>) {
        match leave {
            Leave::File => self.follow_list(window, cx),
            Leave::Close => self.close_preview(window, cx),
            Leave::Quit => {
                if self.may_quit(window, cx) {
                    cx.quit();
                }
            }
        }
    }

    /// The form stays open, and the list selects it again if it still has it.
    fn stay_on_form(&mut self, cx: &mut Context<Self>) {
        let list = self.file_list.read(cx);
        self.unsaved.stayed_from = Some(list.picked_path());
        if let Some(form) = self.preview.read(cx).path().map(PathBuf::from) {
            self.file_list
                .update(cx, |list, cx| list.select_path(&form, cx));
        }
    }

    pub(super) fn save_filled_copy(
        &mut self,
        then: Option<Leave>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.unsaved.saving.is_some() {
            return;
        }
        // The footer says how it went.
        self.leave_expanded(window, cx);
        if self.library.read(cx).is_acting() {
            self.set_status("Wait for the move or copy to finish, then save again.", cx);
            return self.stay_on_form(cx);
        }
        if self.index_busy(cx) {
            return self.stay_on_form(cx);
        }
        let copy = self
            .preview
            .update(cx, |preview, cx| preview.filled_copy(window, cx));
        let Some((original, form)) = copy else {
            return;
        };
        self.unsaved.saving = Some(Saving {
            values: form.values.clone(),
            then,
        });
        let work = cx.background_spawn(async move { form.make() });
        cx.spawn(async move |this, cx| {
            let made = work.await;
            let _ = this.update(cx, |workspace, cx| {
                let why_not = match made {
                    Err(_) => {
                        Some("The filled copy was not saved: the app can't fill in this form.")
                    }
                    Ok(_) if workspace.index_in_use(cx) => {
                        Some("The filled copy was not saved: the app was busy. Save it again.")
                    }
                    Ok(filled) => {
                        let pdf = filled.pdf;
                        let action = FileAction::SaveFilled { original, pdf };
                        workspace
                            .library
                            .update(cx, |library, cx| library.run_file_action(action, cx));
                        None
                    }
                };
                if let Some(why_not) = why_not {
                    workspace.unsaved.saving = None;
                    workspace.set_status(why_not, cx);
                    workspace.stay_on_form(cx);
                }
            });
        })
        .detach();
    }

    /// `operation` is the action that saved the copy; `None` if it was not saved, and then the
    /// footer says why.
    pub(super) fn filled_copy_saved(
        &mut self,
        operation: Option<i64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(saving) = self.unsaved.saving.take() else {
            return;
        };
        let Some(operation) = operation else {
            return self.stay_on_form(cx);
        };
        self.preview.update(cx, |preview, cx| {
            preview.form_saved(saving.values, operation, cx)
        });
        if let Some(leave) = saving.then {
            self.leave_form(leave, window, cx);
        }
    }
}
