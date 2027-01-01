//! The steps a new user sees instead of the documents (spec §6): a folder, then a name.
//! Nothing is labelled until they are done, so no question can come up behind them.

use std::collections::HashSet;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{AppContext as _, Context, Entity, FocusHandle, Subscription, Window};

use crate::settings::OnboardingStep;
use crate::workspace::Workspace;

mod drawing;
mod view;

pub(super) struct Onboarding {
    name: Entity<InputState>,
    /// The user went back to choose another folder.
    went_back: bool,
    /// The step on screen and the one before it, so the papers know where they come from.
    shown: Option<OnboardingStep>,
    came_from: Option<OnboardingStep>,
    /// The steps are done, and the labelling that waited for them has not started yet.
    label_next: bool,
    /// The app was quit after the first step, so it has to look up which files the user added.
    resumed: bool,
    /// Has the keyboard in the folder step, so the menu bar finds the window's actions.
    focus: FocusHandle,
    _name_events: Subscription,
}

impl Onboarding {
    pub(super) fn new(
        step: Option<OnboardingStep>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Onboarding {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Alex Example"));
        let events = cx.subscribe_in(&name, window, |workspace, _, event, window, cx| {
            match event {
                InputEvent::PressEnter { .. } => workspace.finish_onboarding(window, cx),
                // The name shows on a paper as it is typed.
                InputEvent::Change => cx.notify(),
                _ => {}
            }
        });
        Onboarding {
            name,
            went_back: false,
            shown: step,
            came_from: None,
            label_next: false,
            resumed: step == Some(OnboardingStep::Name),
            focus: cx.focus_handle(),
            _name_events: events,
        }
    }

    pub(super) fn folder_added(&mut self) {
        self.went_back = false;
    }
}

impl Workspace {
    /// The step that shows instead of the documents, if any.
    pub(super) fn onboarding_step(&self, cx: &Context<Self>) -> Option<OnboardingStep> {
        let step = self.library.read(cx).settings().onboarding_step()?;
        if self.onboarding.went_back {
            return Some(OnboardingStep::Folder);
        }
        Some(step)
    }

    /// Called when the settings or the step may have changed.
    pub(super) fn follow_onboarding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let step = self.onboarding_step(cx);
        if step == self.onboarding.shown {
            return;
        }
        self.onboarding.came_from = self.onboarding.shown;
        self.onboarding.shown = step;
        if step.is_some() {
            // The user may have removed their last folder in Settings, with a file open. What
            // they filled in there must not be lost.
            self.settings_open = false;
            if !self.has_unsaved_form(cx) {
                self.preview.update(cx, |preview, cx| preview.close(cx));
            }
        }
        self.fit_window_to_columns(cx);
        self.focus_main(window, cx);
        cx.notify();
    }

    /// Gives the keyboard to what fills the window: the list, or the step that shows.
    pub(super) fn focus_main(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.onboarding_step(cx) {
            Some(OnboardingStep::Folder) => self.onboarding.focus.focus(window, cx),
            Some(OnboardingStep::Name) => self
                .onboarding
                .name
                .update(cx, |name, cx| name.focus(window, cx)),
            None => self.file_list.update(cx, |list, cx| list.focus(window, cx)),
        }
    }

    fn back_to_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.onboarding.went_back = true;
        self.follow_onboarding(window, cx);
    }

    /// Continue in the name step.
    pub(super) fn finish_onboarding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.onboarding.name.read(cx).value().trim().to_string();
        self.library
            .update(cx, |library, cx| library.finish_onboarding(name, cx));
        self.onboarding.label_next = true;
        self.follow_onboarding(window, cx);
        self.label_after_onboarding(cx);
    }

    /// The files with no label, from a look at the folders: the user added them in the first step.
    pub(super) fn agree_to_added_files(&mut self, files: &HashSet<String>, cx: &Context<Self>) {
        if self.onboarding.resumed || self.onboarding_step(cx).is_some() {
            self.onboarding.resumed = false;
            self.follower.agree(files.clone());
        }
    }

    /// Starts the labelling that waited for the steps, as soon as the index is free and it is
    /// known which files the user added.
    pub(super) fn label_after_onboarding(&mut self, cx: &mut Context<Self>) {
        let waits = self.onboarding.resumed || self.index_in_use(cx);
        if self.onboarding.label_next && !waits {
            self.onboarding.label_next = false;
            let library = self.library.clone();
            self.classify_within_limit(&library, cx);
        }
    }
}
