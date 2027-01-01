//! The last step, the choice of the AI: nothing is read or sent before it, or after "Not now".
//! The Keychain here is in memory, and a mock provider counts what would be sent.

use std::sync::Mutex;

use doc_packer_core::provider::ApiKey;
use gpui_kit::component::input::InputState;
use gpui_kit::{MouseDownEvent, MouseUpEvent, ScrollDelta, ScrollEvent};

use super::*;
use crate::key_field::KeyField;
use crate::preview::test_pdf::text_pdf;
use crate::settings::ModelSetting;
use crate::workspace::onboarding::ai_step::NEBIUS_INFO;

/// As long as a real one: a shorter one gets a warning.
const FAKE_KEY: &str = concat!(
    "fake-key-not-real-fake-key-not-real-fake-key-not-real-fake-key-not-real-",
    "fake-key-not-real-fake-key-not-real-fake-key-not-real-fake-key-not-real-",
);
/// As if it was cut off when copied.
const SHORT_KEY: &str = "fake-key-not-real";

/// More than the app labels without asking when nobody agreed to them.
const MANY: usize = 25;

impl TestWindow {
    /// A new user with this many documents who has done the first two steps.
    fn at_ai_step(cx: &mut TestAppContext, documents: usize) -> TestWindow {
        let mut window = TestWindow::first_start(cx, &Settings::default(), &[]);
        for n in 0..documents {
            let text = format!("Payslip number {n}");
            fs::write(window.path_of(&format!("{n}.pdf")), text_pdf(&[&text])).unwrap();
        }
        let folder = window.path_of("");
        window.choose_folder(folder);
        window.type_in_step("Jordan Sample");
        window.press("enter");
        assert_eq!(window.step(), Some(OnboardingStep::Ai));
        window
    }

    fn use_mock(&mut self) -> MockProvider {
        self.put_mock(false)
    }

    /// For the hosted model: as live, the user is asked before anything is sent. The second part
    /// says if that happened, and how much had been sent by then.
    fn use_asking_mock(&mut self, answer: bool) -> (MockProvider, Arc<Mutex<Option<usize>>>) {
        let mock = self.put_mock(true);
        let consent = self.cx.update(|_, cx| {
            let panel = self.workspace.read(cx).panel.read(cx);
            Arc::downgrade(panel.consent())
        });
        let asked = Arc::new(Mutex::new(None));
        let (sent, note) = (mock.clone(), asked.clone());
        // A run waits for the answer on the test's own thread, so another one has to give it.
        std::thread::spawn(move || {
            while let Some(consent) = consent.upgrade() {
                if consent.is_waiting() {
                    *note.lock().unwrap() = Some(sent.requests().len());
                    consent.answer(answer);
                }
                drop(consent);
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        (mock, asked)
    }

    fn put_mock(&mut self, asks: bool) -> MockProvider {
        let mock = MockProvider::default();
        self.cx.update(|_, cx| {
            let panel = self.workspace.read(cx).panel.clone();
            panel.update(cx, |panel, _| panel.use_mock(&mock, asks));
        });
        mock
    }

    /// As if Qwen's files were on this Mac.
    fn put_qwen_here(&mut self) {
        self.cx.update(|_, cx| {
            self.workspace.update(cx, |workspace, _| {
                workspace.onboarding.qwen_missing = || None
            })
        });
    }

    fn key(&mut self) -> Entity<KeyField> {
        self.cx
            .update(|_, cx| self.workspace.read(cx).onboarding.key.clone())
    }

    fn key_box(&mut self) -> Entity<InputState> {
        let key = self.key();
        self.cx.update(|_, cx| key.read(cx).input.clone())
    }

    fn stored_key(&mut self) -> bool {
        let key = self.key();
        self.cx
            .update(|_, cx| key.read(cx).keychain().has_key().unwrap())
    }

    fn deny_keychain(&mut self, denies: bool) {
        let key = self.key();
        self.cx.update(|_, cx| key.read(cx).keychain().deny(denies));
    }

    fn key_problem(&mut self) -> Option<String> {
        let key = self.key();
        self.cx
            .update(|_, cx| key.read(cx).problem().map(str::to_string))
    }

    fn has_agreed(&self) -> bool {
        self.saved().provider_notice_acknowledged
    }

    /// Nothing was sent, and nothing is being labelled, also after a while.
    fn check_nothing_sent(&mut self, mock: &MockProvider) {
        self.time_passes();
        // New files wait for real time to pass, so what would stop them is asked directly.
        assert!(!self.may_send());
        assert!(!self.is_labelling());
        assert!(mock.requests().is_empty());
    }

    fn may_send(&mut self) -> bool {
        let workspace = self.workspace.clone();
        self.cx
            .update(|_, cx| workspace.update(cx, |workspace, cx| workspace.may_send(cx)))
    }

    fn paste_key(&mut self, key: &str) {
        let key_box = self.key_box();
        self.cx
            .update(|window, cx| key_box.update(cx, |input, cx| input.set_value(key, window, cx)));
    }

    fn wait_for_requests(&mut self, mock: &MockProvider) {
        self.wait_for("the first request", |window| {
            window.time_passes();
            !mock.requests().is_empty()
        });
        self.wait_for("the end", |window| window.index_is_free());
    }

    fn typed_message(&mut self) -> String {
        self.cx.update(|_, cx| {
            let panel = self.workspace.read(cx).panel.read(cx);
            panel.typed(cx)
        })
    }
}

#[gpui_kit::test]
fn the_last_step_shows_both_cards_and_sends_nothing(cx: &mut TestAppContext) {
    let mut window = TestWindow::at_ai_step(cx, 2);
    let mock = window.use_mock();
    for id in ["use-qwen", "use-deepseek", "ai-later", "onboarding-back"] {
        assert!(window.has(id), "{id}");
    }
    assert!(!window.shows("cloud-needs") && !window.shows("qwen-missing"));
    assert!(!window.shows("file-card") && !window.has("toggle-chat"));
    fs::write(window.path_of("later.pdf"), text_pdf(&["Passport"])).unwrap();
    window.check_nothing_sent(&mock);

    for key in ["cmd-,", "cmd-k", "cmd-n", "cmd-o", "cmd-enter", "enter"] {
        window.press(key);
        assert_eq!(window.step(), Some(OnboardingStep::Ai), "{key}");
        assert!(!window.cx.did_prompt_for_paths(), "{key}");
    }
    window.check_nothing_sent(&mock);
}

#[gpui_kit::test]
fn a_quit_in_the_last_step_starts_there_again(cx: &mut TestAppContext) {
    let window = TestWindow::at_ai_step(cx, 1);
    let mut window = window.restart(cx);
    let mock = window.use_mock();
    assert_eq!(window.step(), Some(OnboardingStep::Ai));
    window.check_nothing_sent(&mock);

    // Back: the name is still in its box, and Continue comes here again.
    window.click("onboarding-back");
    assert_eq!(window.step(), Some(OnboardingStep::Name));
    window.press("enter");
    assert_eq!(window.step(), Some(OnboardingStep::Ai));
    assert_eq!(window.saved().owner_name, "Jordan Sample");
    window.check_nothing_sent(&mock);
}

/// Old files: no `model` line, or one written by the app before this step existed.
#[gpui_kit::test]
fn someone_who_uses_the_app_already_never_sees_the_last_step(cx: &mut TestAppContext) {
    for (line, model) in [
        ("", ModelChoice::Hosted),
        ("model = \"hosted\"", ModelChoice::Hosted),
        ("model = \"this_mac\"", ModelChoice::ThisMac),
    ] {
        let (docs, data) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let folder = docs.path().canonicalize().unwrap();
        let text = format!("folders = [{folder:?}]\nowner_name = \"Jordan Sample\"\n{line}\n");
        fs::write(settings_path(data.path()), text).unwrap();
        let mut window = TestWindow::start(cx, NORMAL, [docs, data]);
        window.time_passes();
        assert_eq!(window.step(), None, "{line}");
        assert!(!window.has("choose-ai"), "{line}");
        let settings = window.cx.update(|_, cx| {
            let library = window.workspace.read(cx).library.read(cx);
            library.settings().clone()
        });
        assert_eq!(settings.chosen_model(), Some(model), "{line}");
        assert_eq!(settings.folders, [folder], "{line}");
        assert_eq!(settings.owner_name, "Jordan Sample", "{line}");
    }
}

#[gpui_kit::test]
fn not_now_opens_the_documents_and_nothing_is_sent(cx: &mut TestAppContext) {
    let mut window = TestWindow::at_ai_step(cx, 2);
    let mock = window.use_mock();
    window.click("ai-later");
    assert_eq!(window.step(), None);
    assert!(window.shows("file-card") && window.has("choose-ai"));
    assert!(window.list_has_keyboard());
    window.check_nothing_sent(&mock);

    let mut window = window.restart(cx);
    let mock = window.use_mock();
    assert_eq!(window.step(), None);
    assert!(window.has("choose-ai"));
    fs::write(window.path_of("later.pdf"), text_pdf(&["Passport"])).unwrap();
    window.check_nothing_sent(&mock);

    // A file dropped from Finder is copied, and no more.
    let letter = window._dirs[1].path().join("letter.pdf");
    fs::write(&letter, text_pdf(&["Letter"])).unwrap();
    let list = window
        .cx
        .update(|_, cx| window.workspace.read(cx).file_list.clone());
    let drop = FileAction::CopyDropped {
        files: vec![letter],
        target: window.path_of(""),
    };
    window
        .cx
        .update(|_, cx| list.update(cx, |_, cx| cx.emit(FileListEvent::Act(drop))));
    window.wait_for("the copy", |window| {
        window.time_passes();
        window.listed_files().contains(&"letter.pdf".to_string())
    });
    window.check_nothing_sent(&mock);

    // Nor after the keys that need an AI, or from the menus.
    for key in ["cmd-enter", "cmd-z", "cmd-n"] {
        window.press(key);
    }
    window.check_nothing_sent(&mock);
    assert_eq!(window.saved().model, ModelSetting::Later);
}

#[gpui_kit::test]
fn the_button_in_the_top_bar_leads_to_the_choice_and_back(cx: &mut TestAppContext) {
    let mut window = TestWindow::at_ai_step(cx, 1);
    let folders = window.saved().folders;
    window.click("ai-later");
    window.press("cmd-,");
    window.click("choose-ai");
    assert_eq!(window.step(), Some(OnboardingStep::Ai));

    // To the documents, not through the other steps, where the folder would go.
    window.click("onboarding-back");
    assert_eq!(window.step(), None);
    assert!(window.shows("file-card") && !window.settings_open());
    assert_eq!(window.saved().folders, folders);

    window.click("choose-ai");
    window.put_qwen_here();
    let mock = window.use_mock();
    window.click("use-qwen");
    assert_eq!(window.step(), None);
    assert!(!window.has("choose-ai"));
    window.wait_for_requests(&mock);
}

#[gpui_kit::test]
fn a_question_without_an_ai_leads_to_the_choice(cx: &mut TestAppContext) {
    let mut window = TestWindow::at_ai_step(cx, 1);
    window.click("ai-later");
    let mock = window.use_mock();
    window.press("cmd-k");
    window.type_in_step("When does my passport expire?");
    window.press("enter");
    assert_eq!(window.step(), Some(OnboardingStep::Ai));
    window.check_nothing_sent(&mock);

    // The question is still there to send.
    window.click("onboarding-back");
    assert!(window.chat_is_on_screen());
    assert_eq!(window.typed_message(), "When does my passport expire?");

    // Also once there is an AI to send it to.
    window.press("cmd-k");
    window.press("enter");
    window.put_qwen_here();
    window.click("use-qwen");
    assert_eq!(window.step(), None);
    assert_eq!(window.typed_message(), "When does my passport expire?");
}

#[gpui_kit::test]
fn a_pack_button_without_an_ai_leads_to_the_choice(cx: &mut TestAppContext) {
    let mut window = TestWindow::at_ai_step(cx, 1);
    window.click("ai-later");
    let mock = window.use_mock();
    window.press("cmd-k");
    window
        .cx
        .update(|window, cx| window.click(("pack", 0u64), cx));
    window.cx.run_until_parked();
    assert_eq!(window.step(), Some(OnboardingStep::Ai));
    window.check_nothing_sent(&mock);
}

#[gpui_kit::test]
fn qwen_says_what_is_missing_and_starts_once_it_is_there(cx: &mut TestAppContext) {
    let mut window = TestWindow::at_ai_step(cx, 2);
    let mock = window.use_mock();
    window.click("use-qwen");
    assert_eq!(window.step(), Some(OnboardingStep::Ai));
    assert!(window.shows("qwen-missing") && !window.has("use-qwen"));
    assert_eq!(window.saved().model, ModelSetting::NotChosen);
    window.check_nothing_sent(&mock);

    window.put_qwen_here();
    assert!(!window.shows("qwen-missing") && window.has("use-qwen"));
    window.click("use-qwen");
    assert_eq!(window.step(), None);
    window.wait_for_requests(&mock);
    let saved = window.saved();
    assert_eq!(saved.chosen_model(), Some(ModelChoice::ThisMac));
    // Not a yes for the cloud: Settings still asks then.
    assert!(!saved.provider_notice_acknowledged);

    let mut window = window.restart(cx);
    assert_eq!(window.step(), None);
    assert!(!window.has("choose-ai"));
}

/// After a restart the app has forgotten which files the user added.
#[gpui_kit::test]
fn the_first_ai_labels_every_file_also_after_a_restart(cx: &mut TestAppContext) {
    for in_settings in [false, true] {
        let mut window = TestWindow::at_ai_step(cx, MANY);
        window.click("ai-later");
        let mut window = window.restart(cx);
        window.time_passes();
        assert!(window.agreed().is_empty());

        window.put_qwen_here();
        if in_settings {
            window.press("cmd-,");
            window.click("model-this-mac");
        } else {
            window.click("choose-ai");
            window.click("use-qwen");
        }
        window.wait_for("the yes to every file", |window| {
            window.time_passes();
            window.agreed().len() == MANY
        });
        // Qwen can't start in tests, and the footer says so: it was started.
        window.wait_for("labelling", |window| !window.status().is_empty());
    }
}

/// In Settings the notice asks once the key is saved, and its yes is for every file.
#[gpui_kit::test]
fn the_cloud_chosen_first_in_settings_asks_and_then_labels_every_file(cx: &mut TestAppContext) {
    let mut window = TestWindow::at_ai_step(cx, MANY);
    window.click("ai-later");
    let mut window = window.restart(cx);
    let (mock, asked) = window.use_asking_mock(true);
    window.time_passes();
    window.press("cmd-,");
    window.click("model-hosted");
    window.time_passes();
    assert_eq!(window.saved().chosen_model(), Some(ModelChoice::Hosted));
    assert_eq!(window.agreed().len(), MANY);
    window.check_nothing_sent(&mock);

    let key_box = window.cx.update(|_, cx| {
        let settings = window.workspace.read(cx).settings.read(cx);
        settings.key.read(cx).input.clone()
    });
    window
        .cx
        .update(|window, cx| key_box.update(cx, |input, cx| input.set_value(FAKE_KEY, window, cx)));
    window.click("save-key");
    window.wait_for_requests(&mock);
    let asked = *asked.lock().unwrap();
    assert_eq!(asked, Some(0), "the question comes before anything is sent");
}

/// The labelling for Qwen waits for a look at the folders. It must not start with Cloud.
#[gpui_kit::test]
fn a_quick_change_from_qwen_to_cloud_starts_nothing(cx: &mut TestAppContext) {
    let mut window = TestWindow::at_ai_step(cx, 2);
    window.click("ai-later");
    let (mock, asked) = window.use_asking_mock(false);
    window.press("cmd-,");
    window.cx.update(|window, cx| {
        window.click("model-this-mac", cx);
        window.click("model-hosted", cx);
    });
    window.cx.run_until_parked();
    assert_eq!(window.saved().chosen_model(), Some(ModelChoice::Hosted));
    assert!(
        !window
            .cx
            .update(|_, cx| window.workspace.read(cx).onboarding.label_next)
    );
    window.check_nothing_sent(&mock);
    assert_eq!(*asked.lock().unwrap(), None);
}

/// A key that was cut off is found only when a run fails, so the step says so first.
#[gpui_kit::test]
fn a_short_key_is_a_yes_only_with_the_second_click(cx: &mut TestAppContext) {
    for pastes_again in [false, true] {
        let mut window = TestWindow::at_ai_step(cx, 2);
        let (mock, asked) = window.use_asking_mock(false);
        window.click("use-deepseek");
        window.type_in_step(SHORT_KEY);
        window.click("agree-and-send");

        assert_eq!(window.step(), Some(OnboardingStep::Ai));
        let key = window.key();
        let warning = window
            .cx
            .update(|_, cx| key.read(cx).warning().map(str::to_string));
        assert_eq!(
            warning.as_deref(),
            Some("Saved. The key is only 17 characters, so check it was copied whole.")
        );
        assert!(window.shows("nebius-key") && window.has("agree-and-send"));
        assert_eq!(window.saved().model, ModelSetting::NotChosen);
        assert!(!window.has_agreed());
        window.check_nothing_sent(&mock);

        // The second half of a double click is not a second answer.
        let position = window.cx.update(|window, _| {
            let agree = window.find("agree-and-send");
            agree.bounds().center()
        });
        window.cx.simulate_event(MouseDownEvent {
            position,
            click_count: 2,
            ..Default::default()
        });
        window.cx.simulate_event(MouseUpEvent {
            position,
            click_count: 2,
            ..Default::default()
        });
        window.cx.run_until_parked();
        assert!(!window.has_agreed());

        if pastes_again {
            window.paste_key(FAKE_KEY);
        }
        window.click("agree-and-send");
        assert_eq!(window.step(), None);
        assert!(window.has_agreed());
        window.wait_for_requests(&mock);
        assert_eq!(*asked.lock().unwrap(), None);
    }
}

#[gpui_kit::test]
fn the_info_icon_tells_where_documents_go_and_picks_nothing(cx: &mut TestAppContext) {
    let sentence = "Nebius may process your documents in another country, and keeps them \
                    unless you turn on zero data retention in your Nebius account.";
    assert_eq!(NEBIUS_INFO, sentence);
    let mut window = TestWindow::at_ai_step(cx, 0);
    assert!(window.has("nebius-info") && !window.shows("nebius-info-text"));

    window
        .cx
        .update(|window, cx| window.hover("nebius-info", cx));
    window.cx.executor().advance_clock(Duration::from_secs(1));
    window.cx.run_until_parked();
    let text = window.bounds("nebius-info-text");
    assert!(
        text.size.height > px(20.0) && text.right() <= px(NORMAL),
        "{text:?}"
    );
    window.click("nebius-info");
    window.cx.update(|window, cx| window.hover("ai-later", cx));
    window.cx.executor().advance_clock(Duration::from_secs(1));
    window.cx.run_until_parked();
    assert!(!window.shows("nebius-info-text"));

    window.tab_to("nebius-info");
    assert!(window.shows("nebius-info-text"));
    window.press("enter");
    window.press("tab");
    assert!(!window.shows("nebius-info-text"));

    window.cx.simulate_accessibility_activation();
    window.cx.run_until_parked();
    let tree = window.cx.update(|window, cx| {
        window.render_frame(cx);
        window.debug_a11y_tree_json().unwrap()
    });
    assert!(tree.contains(sentence), "{tree}");

    let picked = window
        .cx
        .update(|_, cx| window.workspace.read(cx).onboarding.picked);
    assert_eq!(picked, None);
    assert!(window.has("use-deepseek") && !window.shows("cloud-needs"));
}

#[gpui_kit::test]
fn an_old_key_problem_goes_with_the_other_card(cx: &mut TestAppContext) {
    let mut window = TestWindow::at_ai_step(cx, 0);
    window.click("use-deepseek");
    window.click("agree-and-send");
    assert!(window.key_problem().is_some());
    window.click("use-qwen");
    window.click("use-deepseek");
    assert_eq!(window.key_problem(), None);
}

#[gpui_kit::test]
fn a_name_that_is_not_saved_is_said_in_the_last_step(cx: &mut TestAppContext) {
    let mut window = TestWindow::at_ai_step(cx, 0);
    assert!(!window.shows("footer-text"));
    window.click("onboarding-back");
    // A folder in its place, so the file can't be written.
    let path = settings_path(window._dirs[1].path());
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    window.press("enter");
    assert_eq!(window.step(), Some(OnboardingStep::Ai));
    assert!(window.shows("footer-text"));
    assert!(window.status().contains("ettings"), "{}", window.status());
}

#[gpui_kit::test]
fn nothing_goes_to_the_cloud_before_the_click(cx: &mut TestAppContext) {
    let mut window = TestWindow::at_ai_step(cx, 2);
    let (mock, asked) = window.use_asking_mock(false);
    window.click("use-deepseek");
    assert!(window.shows("nebius-key") && window.has("agree-and-send"));
    assert!(!window.has("use-deepseek") && window.has("use-qwen"));
    // The box has the keyboard. Enter is not the click.
    window.type_in_step(FAKE_KEY);
    window.press("enter");
    window.check_nothing_sent(&mock);
    assert!(!window.stored_key() && !window.has_agreed());
    assert_eq!(window.saved().model, ModelSetting::NotChosen);

    window.click("agree-and-send");
    assert_eq!(window.step(), None);
    assert!(window.stored_key() && window.has_agreed());
    assert_eq!(window.saved().chosen_model(), Some(ModelChoice::Hosted));
    window.wait_for_requests(&mock);
    // The same yes as the notice's, so that never comes.
    assert_eq!(*asked.lock().unwrap(), None);

    let key = window.key_box();
    let left = window.cx.update(|_, cx| key.read(cx).value().to_string());
    assert_eq!(left, "");
    for file in fs::read_dir(window._dirs[1].path()).unwrap() {
        let bytes = fs::read(file.unwrap().path()).unwrap();
        let found = bytes
            .windows(FAKE_KEY.len())
            .any(|part| part == FAKE_KEY.as_bytes());
        assert!(!found, "the key is in a file");
    }

    let mut window = window.restart(cx);
    assert_eq!(window.step(), None);
    assert!(window.has_agreed());
}

#[gpui_kit::test]
fn a_key_that_is_not_saved_is_no_yes(cx: &mut TestAppContext) {
    let mut window = TestWindow::at_ai_step(cx, 1);
    let (mock, asked) = window.use_asking_mock(false);
    window.click("use-deepseek");
    window.click("agree-and-send");
    assert_eq!(window.key_problem().as_deref(), Some("Paste a key first."));

    window.deny_keychain(true);
    for (pasted, problem) in [
        ("two words", "That isn't a key"),
        (FAKE_KEY, "macOS didn't allow access"),
    ] {
        window.paste_key(pasted);
        window.click("agree-and-send");
        let said = window.key_problem().unwrap();
        assert!(
            said.starts_with(problem) && !said.contains(pasted),
            "{said}"
        );
        assert_eq!(window.step(), Some(OnboardingStep::Ai));
        assert!(!window.stored_key() && !window.has_agreed());
        assert_eq!(window.saved().model, ModelSetting::NotChosen);
        window.check_nothing_sent(&mock);
    }

    window.deny_keychain(false);
    window.paste_key(FAKE_KEY);
    window.click("agree-and-send");
    assert_eq!(window.step(), None);
    window.wait_for_requests(&mock);
    assert_eq!(*asked.lock().unwrap(), None);
}

#[gpui_kit::test]
fn a_stored_key_is_not_asked_for_but_the_click_is(cx: &mut TestAppContext) {
    let mut window = TestWindow::at_ai_step(cx, 1);
    let (mock, asked) = window.use_asking_mock(false);
    let key = window.key();
    window.cx.update(|_, cx| {
        let fake = ApiKey::new(FAKE_KEY).unwrap();
        key.read(cx).keychain().store(&fake).unwrap();
        key.update(cx, |key, cx| key.check(cx));
    });
    window.cx.run_until_parked();
    window.click("use-deepseek");
    assert!(window.shows("cloud-needs") && !window.shows("nebius-key"));
    window.check_nothing_sent(&mock);
    assert!(!window.has_agreed());

    window.click("agree-and-send");
    assert!(window.has_agreed());
    window.wait_for_requests(&mock);
    assert_eq!(*asked.lock().unwrap(), None);
}

/// Keychain can take a moment. What the user does meanwhile is their answer.
#[gpui_kit::test]
fn leaving_while_the_key_is_saved_takes_the_yes_back(cx: &mut TestAppContext) {
    for leave in ["ai-later", "onboarding-back", "use-qwen"] {
        let mut window = TestWindow::at_ai_step(cx, 1);
        let mock = window.use_mock();
        window.click("use-deepseek");
        window.type_in_step(FAKE_KEY);
        window.cx.update(|window, cx| {
            window.click("agree-and-send", cx);
            window.click(leave, cx);
        });
        window.cx.run_until_parked();
        assert!(window.stored_key(), "{leave}");
        assert!(!window.has_agreed(), "{leave}");
        assert_eq!(window.saved().chosen_model(), None, "{leave}");
        window.check_nothing_sent(&mock);
    }
}

#[gpui_kit::test]
fn a_typed_key_goes_with_the_step(cx: &mut TestAppContext) {
    for leave in ["ai-later", "onboarding-back", "use-qwen"] {
        let mut window = TestWindow::at_ai_step(cx, 0);
        window.click("use-deepseek");
        window.type_in_step(FAKE_KEY);
        window.click(leave);
        let key = window.key_box();
        let left = window.cx.update(|_, cx| key.read(cx).value().to_string());
        assert_eq!(left, "", "{leave}");
    }
}

#[gpui_kit::test]
fn the_last_step_fits_in_a_small_window(cx: &mut TestAppContext) {
    let mut window = TestWindow::at_ai_step(cx, 0);
    for (width, height) in [(NORMAL, 740.0), (SMALLEST, 740.0), (SMALLEST, 420.0)] {
        window.cx.simulate_resize(size(px(width), px(height)));
        window.cx.run_until_parked();
        window.cx.simulate_event(ScrollEvent {
            position: point(px(width / 2.0), px(height / 2.0)),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-1000.0))),
            ..Default::default()
        });
        window.click("use-deepseek");
        window.cx.update(|window, cx| window.render_frame(cx));
        let needs = window.bounds("cloud-needs");
        assert!(needs.left() >= px(14.0) && needs.right() <= px(width - 14.0));
        let key = window.bounds("nebius-key");
        assert!(key.size.width > px(200.0), "{key:?}");
        let (later, agree) = window.cx.update(|window, _| {
            let bounds = |id: &'static str| window.try_find(id).unwrap().bounds();
            (bounds("ai-later"), bounds("agree-and-send"))
        });
        assert!(agree.right() <= needs.right());
        // Under everything that scrolls, and over the step's number.
        assert!(needs.bottom() <= later.top(), "{needs:?} {later:?}");
        assert!(later.bottom() <= window.bounds("onboarding-step").top());
        window.click("use-qwen");
    }
}
