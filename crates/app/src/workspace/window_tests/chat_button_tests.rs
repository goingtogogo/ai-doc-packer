//! The chat opens and closes with a button, and opens by itself when it has something the
//! user must see.

use super::form_tests::NAME;
use super::*;
use crate::pipeline::{Event, RunEnd};

/// What hides the chat before each check.
#[derive(Debug, Clone, Copy)]
enum Hidden {
    Closed,
    BehindSettings,
    BehindTheDocument,
}

const HIDDEN: [Hidden; 3] = [
    Hidden::Closed,
    Hidden::BehindSettings,
    Hidden::BehindTheDocument,
];

impl TestWindow {
    fn panel(&mut self) -> Entity<AgentPanel> {
        self.cx
            .update(|_, cx| self.workspace.read(cx).panel.clone())
    }

    fn with_panel<T>(
        &mut self,
        act: impl FnOnce(&mut AgentPanel, &mut Context<AgentPanel>) -> T,
    ) -> T {
        let panel = self.panel();
        let result = self.cx.update(|_, cx| panel.update(cx, act));
        self.cx.run_until_parked();
        result
    }

    fn chat_shows(&mut self) -> bool {
        let workspace = self.workspace.clone();
        self.cx
            .update(|_, cx| workspace.update(cx, |workspace, cx| workspace.chat_shows(cx)))
    }

    fn has_three_columns(&mut self) -> bool {
        let workspace = self.workspace.clone();
        self.cx
            .update(|_, cx| workspace.update(cx, |workspace, cx| workspace.has_three_columns(cx)))
    }

    fn hide_chat(&mut self, how: Hidden) {
        if self.chat_shows() {
            self.click("toggle-chat");
        }
        match how {
            Hidden::Closed => {}
            Hidden::BehindSettings => {
                self.open_chat();
                self.press("cmd-,");
            }
            Hidden::BehindTheDocument => {
                self.open_chat();
                self.click("expand-preview");
            }
        }
        assert!(!self.chat_shows(), "{how:?}");
    }

    /// Something happens while the chat is hidden, in each way it can be. The chat must show,
    /// and when the user closes it again it must stay closed.
    fn check_it_opens(&mut self, what: &str, happens: impl Fn(&mut TestWindow)) {
        for hidden in HIDDEN {
            self.hide_chat(hidden);
            happens(self);
            self.wait_for(what, TestWindow::chat_shows);
            assert!(self.columns().chat.is_some(), "{what}, {hidden:?}");

            self.click("toggle-chat");
            self.with_panel(|_, cx| cx.notify());
            assert!(!self.chat_shows(), "{what}, {hidden:?}: closed again");
        }
    }

    fn button(&mut self) -> gpui_kit::test::ElementSnapshot {
        self.cx.update(|window, cx| {
            window.render_frame(cx);
            window.find("toggle-chat")
        })
    }

    fn send(&mut self, text: &str) {
        let message = Message::typed(text.to_string());
        self.with_panel(|_, cx| cx.emit(PanelEvent::RunRequested(message)));
    }
}

#[gpui_kit::test]
fn the_button_opens_and_closes_the_chat_which_is_closed_at_start(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    assert!(!window.chat_shows());
    assert_eq!(window.columns().chat, None);
    let closed = window.button();

    window.click("toggle-chat");
    assert!(window.chat_shows());
    // The user can type at once.
    assert!(!window.list_has_keyboard());
    let open = window.button();
    assert_eq!(
        (closed.checked(), open.checked()),
        (Some(false), Some(true))
    );

    window.click("toggle-chat");
    assert!(!window.chat_shows());
    assert!(window.list_has_keyboard());
}

#[gpui_kit::test]
fn the_button_stays_in_place_level_with_the_search_box(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    // In the smallest one the folder's name has no room.
    for width in [WIDE, SMALL, 620.0] {
        window.resize(width);
        for _ in 0..2 {
            let button = window.button().bounds();
            let search = window.bounds("top-search");
            assert_eq!(button.right(), px(width - 12.0), "{width}");
            assert_eq!(
                (button.top(), button.bottom()),
                (search.top(), search.bottom())
            );
            window.click("toggle-chat");
        }
    }
}

#[gpui_kit::test]
fn the_files_take_the_space_of_a_closed_chat_at_every_size(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.press("space");
    for width in [WIDE, 1040.0, SMALL, 600.0] {
        window.resize(width);
        for preview_open in [false, true] {
            if preview_open {
                window.press("space");
            }
            let card = window.bounds("file-card");
            let preview = window.columns().preview;
            let right = width - 12.0 - preview.map_or(0.0, |preview| preview + 12.0);
            assert_eq!((card.left(), card.right()), (px(12.0), px(right)));
            // The bar and the footer stay, and the footer is as wide as the files.
            assert_eq!(window.button().bounds().right(), px(width - 12.0));
            let footer = window.bounds("footer-text");
            assert!(footer.right() > px(width - 30.0), "{width}: {footer:?}");
        }
        window.press("space");
    }
}

#[gpui_kit::test]
fn the_window_needs_room_for_three_only_with_the_preview_and_the_chat(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    assert!(!window.has_three_columns());
    window.click("toggle-chat");
    assert!(window.has_three_columns());
    window.click("toggle-chat");
    window.press("cmd-,");
    assert!(window.has_three_columns());
    window.click("close-preview");
    assert!(!window.has_three_columns());
}

#[gpui_kit::test]
fn the_keys_new_chat_and_add_to_chat_open_it(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.check_it_opens("⌘K", |window| window.press("cmd-k"));
    window.check_it_opens("New chat", |window| window.press("cmd-n"));
    window.check_it_opens("Add to Chat", |window| {
        let file = window.path_of("a.pdf");
        window.cx.update(|_, cx| {
            let list = window.workspace.read(cx).file_list.clone();
            list.update(cx, |_, cx| cx.emit(FileListEvent::AddToChat(vec![file])));
        });
        window.cx.run_until_parked();
        assert!(!window.list_has_keyboard());
    });
}

#[gpui_kit::test]
fn a_closed_chat_keeps_what_was_said_and_the_running_answer(cx: &mut TestAppContext) {
    let mut window = TestWindow::open_with_chat(cx, WIDE);
    let answer = window.with_panel(|panel, cx| {
        panel.pretend_exchange();
        panel.pretend_run(cx)
    });
    window.click("toggle-chat");
    answer.send(Event::Text("Still writing".into())).unwrap();
    window
        .cx
        .executor()
        .advance_clock(Duration::from_millis(100));
    window.cx.run_until_parked();

    assert!(!window.chat_shows());
    window.click("toggle-chat");
    window.with_panel(|panel, _| {
        assert!(panel.is_busy());
        assert!(panel.said().contains("When does my passport expire?"));
        assert!(panel.said().contains("Still writing"));
    });
}

/// Nothing is sent before the answer, so the button can't hide the question either.
#[gpui_kit::test]
fn the_question_before_sending_opens_the_chat_and_stays(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    for hidden in HIDDEN {
        window.hide_chat(hidden);
        window.with_panel(|panel, cx| {
            panel.consent().ask();
            cx.notify();
        });
        assert!(window.chat_shows(), "{hidden:?}");
        window.click("toggle-chat");
        assert!(window.chat_shows(), "{hidden:?}: still asked");

        window.click("notice-refuse");
        window.click("toggle-chat");
        assert!(!window.chat_shows(), "{hidden:?}: answered");
    }
}

/// Labelling a folder asks too. It redraws the library, not the chat.
#[gpui_kit::test]
fn the_question_from_labelling_opens_the_chat(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.cx.update(|_, cx| {
        let workspace = window.workspace.read(cx);
        workspace.panel.read(cx).consent().ask();
        let library = workspace.library.clone();
        library.update(cx, |_, cx| cx.notify());
    });
    window.cx.run_until_parked();
    assert!(window.chat_shows());
}

/// The test settings have no name.
#[gpui_kit::test]
fn the_name_question_opens_the_chat(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.check_it_opens("the name question", |window| window.send("my visa pack"));
}

/// The run ends at the setup error, before there is a provider.
#[gpui_kit::test]
fn a_setup_error_opens_the_chat(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.with_panel(|panel, _| panel.pretend_setup_error());
    window.cx.update(|_, cx| {
        let library = window.workspace.read(cx).library.clone();
        library.update(cx, |library, cx| {
            library.save_owner("Jordan Sample".into(), cx)
        });
    });
    window.check_it_opens("the setup error", |window| window.send("my visa pack"));
}

#[gpui_kit::test]
fn a_failed_run_opens_the_chat(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.check_it_opens("a failed run", |window| {
        window.with_panel(|panel, cx| panel.pretend_failed_run(cx));
    });
}

#[gpui_kit::test]
fn what_apply_export_and_undo_did_opens_the_chat(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.check_it_opens("Apply", |window| {
        window.with_panel(|panel, cx| panel.pretend_applied(cx));
    });
    window.check_it_opens("⌘↩ with no pack", |window| window.press("cmd-enter"));
    window.check_it_opens("⌘Z with nothing to undo", |window| window.press("cmd-z"));
    let db = window
        .cx
        .update(|_, cx| window.workspace.read(cx).library.read(cx).db_path());
    window.check_it_opens("Undo", |window| {
        // No such apply, so it fails.
        window.with_panel(|panel, cx| panel.undo(db.clone().unwrap(), Some(999), cx));
    });
}

/// The footer says it.
#[gpui_kit::test]
fn undoing_a_rename_leaves_the_chat_closed(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.rename("b.pdf", "z.pdf");
    window.press("cmd-z");
    window.wait_for("the undo", |window| !window.is_acting());
    assert!(window.path_of("b.pdf").exists());
    assert!(!window.chat_shows());
}

#[gpui_kit::test]
fn settings_gives_the_place_back_as_it_was(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    for chat_open in [false, true] {
        for close in ["cmd-,", "escape"] {
            window.press("cmd-,");
            assert!(window.settings_open() && window.columns().chat.is_some());
            assert_eq!(window.button().checked(), Some(false));
            if close == "escape" {
                // The first one closes the preview.
                window.press("escape");
            }
            window.press(close);
            assert!(!window.settings_open());
            assert_eq!(window.chat_shows(), chat_open, "{close}");
            if close == "escape" {
                window.press("space");
            }
        }
        window.click("toggle-chat");
    }

    // The button shows the chat in the place of Settings.
    window.press("cmd-,");
    window.click("toggle-chat");
    assert!(window.chat_shows() && !window.settings_open());
}

impl TestWindow {
    fn type_in_settings(&mut self, text_box: &'static str, text: &str) {
        self.press("cmd-,");
        self.click_middle(text_box);
        self.cx.update(|window, cx| window.input(text, cx));
        self.cx.run_until_parked();
    }

    fn is_typing_in_settings(&mut self) -> bool {
        self.cx.update(|window, cx| {
            let settings = self.workspace.read(cx).settings.read(cx);
            settings.is_typing(window, cx)
        })
    }

    fn typed_owner(&mut self) -> String {
        self.cx.update(|_, cx| {
            let settings = self.workspace.read(cx).settings.read(cx);
            settings.typed_owner(cx)
        })
    }

    fn run_fails(&mut self) {
        self.with_panel(|panel, cx| panel.pretend_failed_run(cx));
    }

    fn save_owner(&mut self, name: &str) {
        self.cx.update(|_, cx| {
            let library = self.workspace.read(cx).library.clone();
            library.update(cx, |library, cx| library.save_owner(name.into(), cx));
        });
        self.cx.run_until_parked();
    }
}

#[gpui_kit::test]
fn a_form_box_keeps_the_keyboard_when_the_chat_opens_by_itself(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.click("expand-preview");
    window.click_middle(NAME);
    window.type_text("Jor");
    window.run_fails();
    assert!(window.chat_shows() && !window.is_expanded());

    // Space and Enter would do something else in the list.
    window.type_text("dan S");
    assert!(window.preview_has_keyboard() && !window.list_has_keyboard());
    assert!(window.is_open() && !window.cx.has_pending_prompt());
}

/// Settings covers the chat, and the user types somewhere else.
#[gpui_kit::test]
fn the_search_box_keeps_the_keyboard_when_the_chat_opens_by_itself(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.press("cmd-,");
    window.press("/");
    window.type_text("a");
    window.run_fails();
    assert!(window.chat_shows());
    window.type_text(".pdf");
    assert_eq!(window.search_text(), "a.pdf");
}

#[gpui_kit::test]
fn the_chat_waits_while_the_user_types_in_settings(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    for text_box in ["owner-name", "api-key"] {
        window.type_in_settings(text_box, "Jordan");
        window.run_fails();
        assert!(
            window.settings_open() && window.is_typing_in_settings(),
            "{text_box}"
        );
        window.press("cmd-,");
        assert!(window.chat_shows(), "{text_box}");
        window.click("toggle-chat");
    }
}

/// Labelling waits for this answer, so it shows as soon as nothing typed is at risk.
#[gpui_kit::test]
fn the_question_before_sending_shows_once_the_name_is_saved(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.type_in_settings("owner-name", "Jordan");
    window.with_panel(|panel, cx| {
        panel.consent().ask();
        cx.notify();
    });
    assert!(window.settings_open());
    window.click("save-settings");
    assert!(window.chat_shows());
}

#[gpui_kit::test]
fn a_name_not_saved_yet_is_kept_while_settings_is_closed(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.type_in_settings("owner-name", "Jordan");
    window.click("toggle-chat");
    assert!(window.chat_shows() && !window.settings_open());
    window.press("cmd-,");
    assert_eq!(window.typed_owner(), "Jordan");

    // A name saved in the chat since then is newer.
    window.press("cmd-,");
    window.save_owner("Priya Sample");
    window.press("cmd-,");
    assert_eq!(window.typed_owner(), "Priya Sample");
}

#[gpui_kit::test]
fn the_plan_is_on_screen_behind_the_folder_dialog(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.with_panel(|panel, cx| panel.answer_with_plan(cx));
    for hidden in HIDDEN {
        window.hide_chat(hidden);
        window.press("cmd-enter");
        assert!(window.cx.did_prompt_for_paths(), "{hidden:?}");
        assert!(window.chat_shows(), "{hidden:?}");
        window.cx.simulate_path_prompt_response(|_| None);
        window.cx.run_until_parked();
    }
}

/// Nobody has to send a message first to learn that none can run.
#[gpui_kit::test]
fn the_chat_is_open_at_start_with_a_setup_error(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    let library = window
        .cx
        .update(|_, cx| window.workspace.read(cx).library.clone());
    for (has_error, opens) in [(false, false), (true, true)] {
        let shows = window.cx.update(|window, cx| {
            let panel = cx.new(|cx| AgentPanel::new(window, cx));
            if has_error {
                panel.update(cx, |panel, _| panel.pretend_setup_error());
            }
            let started = Instant::now();
            let workspace =
                cx.new(|cx| Workspace::with_panel(started, library.clone(), panel, window, cx));
            workspace.update(cx, |workspace, cx| workspace.chat_shows(cx))
        });
        assert_eq!(shows, opens);
    }
}

impl TestWindow {
    fn dot_shows(&mut self) -> bool {
        self.cx.update(|window, cx| {
            window.render_frame(cx);
            self.workspace
                .update(cx, |workspace, cx| workspace.has_unseen_answer(cx))
        })
    }

    fn run_answers(&mut self) {
        self.with_panel(|panel, cx| panel.answer_with_plan(cx));
    }
}

#[gpui_kit::test]
fn a_dot_says_an_answer_came_until_the_chat_opens(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    for hidden in HIDDEN {
        window.hide_chat(hidden);
        assert!(!window.dot_shows(), "{hidden:?}: nothing came yet");
        window.run_answers();
        assert!(!window.chat_shows(), "{hidden:?}: an answer opens nothing");
        assert!(window.dot_shows(), "{hidden:?}");
        window.press("cmd-k");
        assert!(window.chat_shows() && !window.dot_shows(), "{hidden:?}");
        window.click("toggle-chat");
        assert!(!window.dot_shows(), "{hidden:?}: it was seen");
    }
}

#[gpui_kit::test]
fn the_dot_is_drawn_on_the_button(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.run_answers();
    let dot = window.bounds("answer-dot");
    let button = window.button().bounds();
    assert!(button.contains(&dot.origin) && button.contains(&dot.bottom_right()));
    // It does not stand in the way of a click.
    window.click_middle("answer-dot");
    assert!(window.chat_shows());
}

#[gpui_kit::test]
fn no_dot_for_what_was_seen_stopped_or_removed(cx: &mut TestAppContext) {
    let mut window = TestWindow::open_with_chat(cx, WIDE);
    window.run_answers();
    window.click("toggle-chat");
    assert!(!window.dot_shows(), "the chat was open");

    window.with_panel(|panel, cx| panel.pretend_run_end(RunEnd::Stopped, cx));
    assert!(!window.dot_shows(), "the user stopped it");

    window.run_answers();
    assert!(window.dot_shows());
    window.with_panel(|panel, cx| panel.clear(cx));
    assert!(!window.dot_shows(), "New chat removed it");

    window.run_fails();
    assert!(window.chat_shows() && !window.dot_shows());
}

/// The failed run does not open the chat there, so the dot has to say it.
#[gpui_kit::test]
fn a_dot_says_a_run_failed_while_the_user_types_in_settings(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.type_in_settings("owner-name", "Jordan");
    window.run_fails();
    assert!(window.settings_open() && window.dot_shows());
    window.press("cmd-,");
    assert!(window.chat_shows() && !window.dot_shows());
}
