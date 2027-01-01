//! The steps a new user sees instead of the documents (spec §6): a folder, a name, then the AI.
//! Nothing is labelled until they are done, so no question can come up behind them.

use std::collections::HashSet;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{AppContext as _, Context, Entity, FocusHandle, ScrollHandle, Subscription, Window};

use crate::key_field::{KeyField, KeySaved};
use crate::local_model::what_is_missing;
use crate::settings::{ModelChoice, OnboardingStep};
use crate::workspace::Workspace;

pub(super) mod ai_step;
mod drawing;
mod view;

pub(super) struct Onboarding {
    pub(super) name: Entity<InputState>,
    /// The step on screen and the one before it, so the papers know where they come from.
    shown: Option<OnboardingStep>,
    came_from: Option<OnboardingStep>,
    /// The steps are done, and the labelling that waited for them has not started yet.
    pub(super) label_next: bool,
    /// The user agreed to every file that has no label at the next look at the folders.
    agree_to_all: bool,
    /// "Choose an AI" opened the last step again, from the documents.
    reopened: bool,
    /// The card of the last step the user clicked. What belongs to it shows under the cards.
    pub(super) picked: Option<ModelChoice>,
    pub(super) key: Entity<KeyField>,
    scroll: ScrollHandle,
    /// The info icon on the DeepSeek card.
    pub(super) info_focus: FocusHandle,
    /// They clicked "Agree and send my documents", and the key is still being saved.
    agreed: bool,
    /// Tests can't have Qwen's files, so they replace this.
    pub(super) qwen_missing: fn() -> Option<String>,
    /// Has the keyboard in the folder and AI steps, so the menu bar finds the window's actions.
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl Onboarding {
    pub(super) fn new(
        step: Option<OnboardingStep>,
        saved_name: String,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Onboarding {
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Alex Example")
                .default_value(saved_name)
        });
        let key = cx.new(|cx| KeyField::new("Nebius API key", window, cx));
        if step == Some(OnboardingStep::Ai) {
            key.update(cx, |key, cx| key.check(cx));
        }
        let name_events = cx.subscribe_in(&name, window, |workspace, _, event, window, cx| {
            match event {
                InputEvent::PressEnter { .. } => workspace.finish_name_step(window, cx),
                // The name shows on a paper as it is typed.
                InputEvent::Change => cx.notify(),
                _ => {}
            }
        });
        let subscriptions = vec![
            name_events,
            cx.observe(&key, |workspace, _, cx| {
                // It may have to say why the key was not saved.
                if workspace.onboarding.picked.is_some() {
                    workspace.onboarding.scroll.scroll_to_bottom();
                }
                cx.notify();
            }),
            cx.subscribe_in(&key, window, |workspace, _, _: &KeySaved, window, cx| {
                // Not if they left the step or changed their mind meanwhile.
                if !workspace.onboarding.agreed {
                    return;
                }
                if workspace.onboarding.key.read(cx).warning().is_some() {
                    // They read it first, and agree again or paste the whole key.
                    workspace.onboarding.agreed = false;
                } else {
                    workspace.use_cloud(window, cx);
                }
            }),
        ];
        Onboarding {
            name,
            shown: step,
            came_from: None,
            label_next: false,
            // The app was quit after the first step, so it forgot which files the user added.
            agree_to_all: step == Some(OnboardingStep::Name),
            reopened: false,
            picked: None,
            key,
            scroll: ScrollHandle::new(),
            info_focus: cx.focus_handle(),
            agreed: false,
            qwen_missing: what_is_missing,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }
}

impl Workspace {
    /// The step that shows instead of the documents, if any.
    pub(super) fn onboarding_step(&self, cx: &Context<Self>) -> Option<OnboardingStep> {
        let not_done = self.library.read(cx).settings().onboarding_step();
        not_done.or(self.onboarding.reopened.then_some(OnboardingStep::Ai))
    }

    /// Called when the settings or the step may have changed.
    pub(super) fn follow_onboarding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let step = self.onboarding_step(cx);
        if step == self.onboarding.shown {
            return;
        }
        self.onboarding.came_from = self.onboarding.shown;
        self.onboarding.shown = step;
        self.pick_ai(None, window, cx);
        if step == Some(OnboardingStep::Ai) {
            self.onboarding.key.update(cx, |key, cx| key.check(cx));
        }
        if step.is_some() {
            // The user may have removed their last folder in Settings, with a file open. What
            // they filled in there must not be lost.
            self.settings_open = false;
            if step != Some(OnboardingStep::Ai) && !self.has_unsaved_form(cx) {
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
            Some(OnboardingStep::Folder | OnboardingStep::Ai) => {
                self.onboarding.focus.focus(window, cx)
            }
            Some(OnboardingStep::Name) => self
                .onboarding
                .name
                .update(cx, |name, cx| name.focus(window, cx)),
            None => self.file_list.update(cx, |list, cx| list.focus(window, cx)),
        }
    }

    fn back_to_folder(&mut self, cx: &mut Context<Self>) {
        self.library
            .update(cx, |library, cx| library.take_back_folders(cx));
        // Also looks at the folders, which clears the index of the one taken back.
        self.watch_folders(cx);
    }

    /// Continue in the name step.
    pub(super) fn finish_name_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.onboarding.name.read(cx).value().trim().to_string();
        self.library
            .update(cx, |library, cx| library.finish_name_step(name, cx));
        self.onboarding.label_next = self.onboarding_step(cx).is_none();
        self.follow_onboarding(window, cx);
        self.label_after_onboarding(cx);
    }

    /// Shows the AI step over the documents, if there is still no AI.
    pub(super) fn choose_ai(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = self.library.read(cx).settings().chosen_model();
        self.onboarding.reopened = chosen.is_none();
        self.follow_onboarding(window, cx);
    }

    /// The arrow in the AI step: to where the user came from. Not through the name step to the
    /// folder step, which would take every folder off the list.
    fn back_from_ai(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.onboarding.reopened {
            self.onboarding.reopened = false;
        } else {
            self.library
                .update(cx, |library, cx| library.back_to_name(cx));
        }
        self.follow_onboarding(window, cx);
    }

    /// "Not now": the documents show, with no labels.
    fn choose_later(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.onboarding.reopened = false;
        self.library
            .update(cx, |library, cx| library.choose_later(cx));
        self.follow_onboarding(window, cx);
    }

    /// Anything typed for the other card goes, and a yes that waits for its key no longer counts.
    fn pick_ai(&mut self, model: Option<ModelChoice>, window: &mut Window, cx: &mut Context<Self>) {
        self.onboarding.picked = model;
        self.onboarding.agreed = false;
        self.onboarding.key.update(cx, |key, cx| {
            key.clear(window, cx);
            // An old problem goes too.
            if key.problem().is_some() {
                key.check(cx);
            }
        });
        if model.is_some() {
            // What the card needs shows under it, which a low window may not reach.
            self.onboarding.scroll.scroll_to_bottom();
        }
        cx.notify();
    }

    /// "Use Qwen": starts, or says what is missing.
    fn use_qwen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pick_ai(Some(ModelChoice::ThisMac), window, cx);
        if (self.onboarding.qwen_missing)().is_none() {
            self.library.update(cx, |library, cx| {
                library.save_model(ModelChoice::ThisMac, cx)
            });
            self.ai_chosen(ModelChoice::ThisMac, window, cx);
        }
    }

    /// "Use DeepSeek": only shows what it needs. Nothing is sent before the user agrees.
    fn pick_cloud(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pick_ai(Some(ModelChoice::Hosted), window, cx);
        let key = self.onboarding.key.read(cx);
        if !key.is_stored() {
            let input = key.input.clone();
            input.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// "Agree and send my documents". It is not a yes yet if the key has to be saved first.
    fn agree_to_cloud(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.onboarding.key.read(cx);
        if key.is_stored() && key.is_empty(cx) {
            return self.use_cloud(window, cx);
        }
        self.onboarding.agreed = true;
        self.onboarding
            .key
            .update(cx, |key, cx| key.save(window, cx));
    }

    fn use_cloud(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.library
            .update(cx, |library, cx| library.agree_to_cloud(cx));
        self.ai_chosen(ModelChoice::Hosted, window, cx);
    }

    fn ai_chosen(&mut self, model: ModelChoice, window: &mut Window, cx: &mut Context<Self>) {
        self.panel
            .update(cx, |panel, cx| panel.model_changed(model, cx));
        self.onboarding.reopened = false;
        self.follow_onboarding(window, cx);
        self.agree_to_every_file(true, cx);
    }

    /// The user's first AI: every file there is gets a label, also those found before a restart.
    /// Without `label_now` the labelling waits for the user's next step.
    pub(super) fn agree_to_every_file(&mut self, label_now: bool, cx: &mut Context<Self>) {
        self.onboarding.label_next = label_now;
        self.onboarding.agree_to_all = true;
        let _ = self.changed.try_send(());
        cx.notify();
    }

    /// The files with no label, from a look at the folders: the user added them in the first step.
    pub(super) fn agree_to_added_files(&mut self, files: &HashSet<String>, cx: &Context<Self>) {
        let asks_name = self.onboarding_step(cx) == Some(OnboardingStep::Name);
        if self.onboarding.agree_to_all || asks_name {
            self.onboarding.agree_to_all = false;
            self.follower.agree(files.clone());
        }
    }

    /// Starts the labelling that waited for the steps, as soon as the index is free and it is
    /// known which files the user added.
    pub(super) fn label_after_onboarding(&mut self, cx: &mut Context<Self>) {
        let waits = self.onboarding.agree_to_all || self.index_in_use(cx);
        if self.onboarding.label_next && !waits {
            self.onboarding.label_next = false;
            let library = self.library.clone();
            self.classify_within_limit(&library, cx);
        }
    }
}
