//! Saving a filled copy of a form, and the question before the user leaves one with values
//! that are not saved (ADR 0010).

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::{App, AppContext as _, Context, PromptButton, PromptLevel, Window};

use crate::footer::{Cause, FooterMessage};
use crate::keymap::Quit;
use crate::preview::TEXT_REFUSED;
use crate::preview::form::Values;
use crate::quit_event;
use crate::user_actions::FileAction;
use crate::workspace::Workspace;

// GPUI puts the keyboard on the last button that isn't `PromptButton::cancel`, and Space presses
// it. So "Cancel" is a plain button here. macOS still gives it Esc, for its name.
pub(super) fn form_answers() -> [PromptButton; 3] {
    ["Save a copy", "Discard", "Cancel"].map(PromptButton::new)
}

pub(super) fn waiting_answers() -> [PromptButton; 3] {
    ["Wait, then quit", "Quit now", "Cancel"].map(PromptButton::new)
}

/// Why a filled copy was not saved: for the footer, and in full.
type WhyNotSaved = (&'static str, &'static str);

const BUSY: WhyNotSaved = (
    "the app was busy; save it again in a moment",
    "The app was busy with your files; save it again in a moment",
);
const BAD_TEXT: WhyNotSaved = ("change or clear the text in the red box", TEXT_REFUSED);
const BOX_REFUSED: WhyNotSaved = (
    "one box can't be filled in; check the form",
    "One box can't be filled in, so it is as it was before; check the form, then save again",
);

fn not_saved_message((short, full): WhyNotSaved) -> FooterMessage {
    FooterMessage::problem(
        Cause::FileAction,
        format!("Copy not saved: {short}"),
        format!("The filled copy was not saved. {full}"),
    )
}

fn quits_once_saved() -> FooterMessage {
    FooterMessage::done(
        Cause::FileAction,
        "Quits once saved; press ⌘Q again to quit now",
        "The app quits once the filled copy is saved. To quit now, press ⌘Q again.",
    )
}

/// What the user was about to do. If they do more while a question is open, the last of these
/// counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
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
    /// What the open question is about.
    asking: Option<Leave>,
    saving: Option<Saving>,
    /// The user chose to quit while a copy was being saved.
    quit_now: bool,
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
            let must_ask = workspace.read_with(cx, |workspace, cx| {
                workspace.has_unsaved_form(cx) && !workspace.unsaved.quit_now
            });
            if !must_ask.unwrap_or(false) {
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

    /// The user asked for a file themselves, so they are asked again even if they chose to stay
    /// before.
    pub(super) fn ask_again(&mut self) {
        self.unsaved.stayed_from = None;
    }

    /// The form was deleted or renamed on disk, so the list has another file selected. The user
    /// did nothing, so there is no question.
    pub(super) fn stay_if_only_the_disk_changed(&mut self, cx: &App) {
        let list = self.file_list.read(cx);
        if self.preview.read(cx).would_leave_form(list) {
            self.unsaved.stayed_from = Some(list.picked_path());
        }
    }

    pub(super) fn ask_about_form(
        &mut self,
        leave: Leave,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(asked) = &mut self.unsaved.asking {
            *asked = leave.max(*asked);
            return;
        }
        // It is being saved already: go on after that.
        if let Some(saving) = &mut self.unsaved.saving {
            let quits_already = saving.then == Some(Leave::Quit);
            saving.then = saving.then.max(Some(leave));
            if quits_already && leave == Leave::Quit {
                self.ask_about_waiting(window, cx);
            } else if leave == Leave::Quit {
                self.show(quits_once_saved(), cx);
            }
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "Save a copy of this form?",
            Some("What you filled in is not saved yet. The original file stays as it is."),
            &form_answers(),
            cx,
        );
        self.unsaved.asking = Some(leave);
        let answer = async move { answer.await.ok() };
        self.when_answered(
            answer,
            window,
            cx,
            |workspace, answer, leave, window, cx| match answer {
                Some(0) => workspace.save_filled_copy(Some(leave), window, cx),
                Some(1) => {
                    workspace
                        .preview
                        .update(cx, |preview, cx| preview.discard_form(cx));
                    workspace.leave_form(leave, window, cx);
                }
                _ => workspace.stay_on_form(cx),
            },
        );
    }

    /// A disk can hang for good, and that must not keep the app from quitting.
    fn ask_about_waiting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Warning,
            "The filled copy is still being saved",
            Some("If you quit now, what you filled in may be lost."),
            &waiting_answers(),
            cx,
        );
        self.unsaved.asking = Some(Leave::Quit);
        let answer = async move { answer.await.ok() };
        self.when_answered(
            answer,
            window,
            cx,
            |workspace, answer, leave, window, cx| {
                match (answer, &mut workspace.unsaved.saving) {
                    (Some(0), Some(_)) => {}
                    // The save has ended meanwhile.
                    (Some(0), None) => workspace.leave_form(leave, window, cx),
                    (Some(1), _) => {
                        workspace.unsaved.quit_now = true;
                        window.dispatch_action(Box::new(Quit), cx);
                    }
                    (_, saving) => {
                        if let Some(saving) = saving {
                            saving.then = None;
                        }
                        workspace.stay_on_form(cx);
                    }
                }
            },
        );
    }

    /// Calls `act` with the number of the pressed button and the last thing the user was about
    /// to do.
    fn when_answered(
        &self,
        answer: impl Future<Output = Option<usize>> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
        act: fn(&mut Workspace, Option<usize>, Leave, &mut Window, &mut Context<Workspace>),
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let _ = this.update_in(cx, |workspace, window, cx| {
                if let Some(leave) = workspace.unsaved.asking.take() {
                    act(workspace, answer, leave, window, cx);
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
                    window.dispatch_action(Box::new(Quit), cx);
                }
            }
        }
    }

    /// The form stays open, and the list selects it again if it still has it.
    fn stay_on_form(&mut self, cx: &mut Context<Self>) {
        quit_event::cancel(cx);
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
        if self.index_in_use(cx) {
            // Answers also while the footer shows how far the app is.
            self.index_busy(cx);
            return self.not_saved(BUSY, cx);
        }
        if self.preview.read(cx).has_refused_text() {
            return self.not_saved(BAD_TEXT, cx);
        }
        let copy = self
            .preview
            .update(cx, |preview, cx| preview.filled_copy(window, cx));
        let Some((original, form)) = copy else {
            return;
        };
        self.file_action_starts(cx);
        self.unsaved.saving = Some(Saving {
            values: form.values.clone(),
            then,
        });
        let values = form.values.clone();
        let work = cx.background_spawn(async move { form.make() });
        cx.spawn(async move |this, cx| {
            let made = work.await;
            let _ = this.update(cx, |workspace, cx| match &made.filled {
                Some(_) if made.refused.is_empty() && workspace.index_in_use(cx) => {
                    workspace.index_busy(cx);
                    workspace.not_saved(BUSY, cx)
                }
                Some(filled) if made.refused.is_empty() => {
                    let pdf = filled.pdf.clone();
                    // The user may have renamed or moved it meanwhile.
                    let shown = workspace.preview.read(cx).path();
                    let original = shown.map_or(original, |path| path.to_path_buf());
                    let original = workspace.library.read(cx).path_now(original);
                    let action = FileAction::SaveFilled { original, pdf };
                    workspace
                        .library
                        .update(cx, |library, cx| library.run_file_action(action, cx));
                }
                _ => {
                    workspace
                        .preview
                        .update(cx, |preview, cx| preview.form_made(&values, made, cx));
                    let why = match workspace.preview.read(cx).has_refused_text() {
                        true => BAD_TEXT,
                        false => BOX_REFUSED,
                    };
                    workspace.not_saved(why, cx);
                }
            });
        })
        .detach();
    }

    /// As if the disk never answered.
    #[cfg(test)]
    pub fn save_for_ever(&mut self) {
        self.unsaved.saving = Some(Saving {
            values: Arc::default(),
            then: None,
        });
    }

    fn not_saved(&mut self, why: WhyNotSaved, cx: &mut Context<Self>) {
        self.unsaved.saving = None;
        self.show(not_saved_message(why), cx);
        self.stay_on_form(cx);
    }

    /// If it was not saved, the footer says why.
    pub(super) fn filled_copy_saved(
        &mut self,
        saved: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(saving) = self.unsaved.saving.take() else {
            return;
        };
        if !saved {
            return self.stay_on_form(cx);
        }
        self.preview
            .update(cx, |preview, cx| preview.form_saved(saving.values, cx));
        if let Some(leave) = saving.then {
            self.leave_form(leave, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::footer::assert_short;

    #[test]
    fn the_messages_about_a_copy_read_at_a_glance() {
        for why in [BUSY, BAD_TEXT, BOX_REFUSED] {
            assert_short(&not_saved_message(why));
        }
        assert_short(&quits_once_saved());
    }
}
