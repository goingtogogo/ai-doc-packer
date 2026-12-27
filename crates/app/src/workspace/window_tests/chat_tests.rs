//! "Open" next to a file in the chat shows it in the list and the preview.

use super::form_tests::{NAME, QUESTION};
use super::*;

impl TestWindow {
    /// The chat has an answer that cites this file.
    fn answer_cites(&mut self, name: &str) {
        let file = self.path_of(name);
        let panel = self
            .cx
            .update(|_, cx| self.workspace.read(cx).panel.clone());
        self.cx.update(|_, cx| {
            panel.update(cx, |panel, cx| panel.answer_with_files(&[file], cx));
        });
        self.cx.run_until_parked();
        self.cx.update(|window, cx| window.render_frame(cx));
    }

    /// The answer's "Open" button.
    fn click_open(&mut self) {
        self.cx
            .update(|window, cx| window.click(("open-file", 0_usize), cx));
        self.cx.run_until_parked();
    }

    fn search_text(&mut self) -> String {
        self.cx.update(|_, cx| {
            let filter = self.workspace.read(cx).file_list.read(cx).filter();
            filter.read(cx).value().to_string()
        })
    }

    fn search(&mut self, text: &str) {
        self.cx.update(|window, cx| {
            let list = self.workspace.read(cx).file_list.clone();
            list.update(cx, |list, cx| list.focus(window, cx));
        });
        self.press("/");
        self.paste(text);
        assert_eq!(self.search_text(), text);
    }
}

#[gpui_kit::test]
fn open_in_the_chat_shows_a_file_in_a_shut_folder(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.answer_cites("visa/c.pdf");
    window.click_open();
    window.check_file("visa/c.pdf");
    assert_eq!(window.on_screen().pages, 3);
    // The keys work as after a double-click.
    assert!(window.list_has_keyboard());
    window.press("space");
    assert!(!window.is_open());

    window.click_open();
    assert!(window.is_open());
    window.check_file("visa/c.pdf");
}

#[gpui_kit::test]
fn open_in_the_chat_clears_a_search_only_if_it_hides_the_file(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.search("b.pdf");
    window.answer_cites("b.pdf");
    window.click_open();
    window.check_file("b.pdf");
    assert_eq!(window.search_text(), "b.pdf");

    window.answer_cites("visa/c.pdf");
    window.click_open();
    window.check_file("visa/c.pdf");
    assert_eq!(window.search_text(), "");
}

#[gpui_kit::test]
fn open_in_the_chat_works_in_a_small_window(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, SMALL);
    window.answer_cites("visa/c.pdf");
    for closed_first in [false, true] {
        if closed_first {
            window.press("space");
            assert!(window.columns().list.is_some());
        }
        window.click_open();
        window.check_file("visa/c.pdf");
        assert_eq!(window.columns().list, None);
    }
    window.press("escape");
    assert!(!window.is_open());
}

#[gpui_kit::test]
fn open_in_the_chat_asks_before_it_leaves_a_form(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.click_middle(NAME);
    window.type_text("Jordan");
    window.answer_cites("visa/c.pdf");
    // Asked each time, also right after "Cancel".
    for answer in ["Cancel", "Cancel", "Discard"] {
        window.check_file("a.pdf");
        window.click_open();
        let (question, _) = window.cx.pending_prompt().expect("a question");
        assert_eq!(question, QUESTION);
        assert_eq!(window.preview_file().as_deref(), Some("a.pdf"));
        window.cx.simulate_prompt_answer(answer);
        window.cx.run_until_parked();
    }
    window.check_file("visa/c.pdf");
}

/// The search hides the form, so the list can't select it again after "Cancel".
#[gpui_kit::test]
fn open_in_the_chat_asks_again_when_the_search_hides_the_form(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.click_middle(NAME);
    window.type_text("Jordan");
    window.search("c.pdf");
    window.answer_cites("visa/c.pdf");
    for answer in ["Cancel", "Discard"] {
        window.click_open();
        assert!(window.cx.has_pending_prompt(), "before {answer}");
        window.cx.simulate_prompt_answer(answer);
        window.cx.run_until_parked();
    }
    window.check_file("visa/c.pdf");
}

#[gpui_kit::test]
fn open_in_the_chat_says_when_the_file_is_gone(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.answer_cites("b.pdf");
    window.rename("b.pdf", "z.pdf");
    window.click_open();
    window.check_file("a.pdf");
    assert_eq!(window.status(), FILE_GONE);
}
