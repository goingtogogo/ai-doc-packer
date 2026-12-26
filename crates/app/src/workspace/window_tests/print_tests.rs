//! ⌘P in the whole window. The panel is a stand-in, so nothing opens and nothing is printed.

use super::*;
use crate::preview::print::fake_panel;
use crate::preview::test_pdf::fixture;

const A_PDF: (&str, usize) = ("a.pdf", 12);

/// The panels opened since the last call, each with its file and number of pages.
fn check_panels(window: &TestWindow, expected: &[(&str, usize)], when: &str) {
    let shown = fake_panel::take();
    let shown: Vec<_> = shown.iter().map(|(name, n)| (name.as_str(), *n)).collect();
    assert_eq!(shown, expected, "{when}");
    assert!(!window.cx.has_pending_prompt(), "{when}");
}

impl TestWindow {
    /// The key alone: reading the file has not started when this returns.
    fn press_only(&mut self, key: &str) {
        self.cx.update(|window, cx| window.press(key, cx));
    }
}

#[gpui_kit::test]
fn cmd_p_prints_the_whole_file_whatever_has_the_keyboard(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.on_screen();
    window.press("cmd-p");
    check_panels(&window, &[A_PDF], "list");
    window.click_page();
    window.press("cmd-p");
    check_panels(&window, &[A_PDF], "page");
    window.tab_to("zoom-in");
    window.press("cmd-p");
    check_panels(&window, &[A_PDF], "button");
    window.press("cmd-k");
    window.press("cmd-p");
    check_panels(&window, &[A_PDF], "chat");

    window.click("expand-preview");
    window.press("cmd-p");
    check_panels(&window, &[A_PDF], "expanded");
    assert!(window.is_expanded());
    window.press("escape");
    window.resize(SMALL);
    window.press("cmd-p");
    check_panels(&window, &[A_PDF], "small window");
}

#[gpui_kit::test]
fn with_no_file_to_see_cmd_p_does_nothing(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    fs::write(window.path_of("b.pdf"), "not a document").unwrap();
    window.go_to("b.pdf", "down");
    window.wait_until(|shown| shown.failed);
    window.press("cmd-p");
    check_panels(&window, &[], "a message in the column");

    window.go_to("a.pdf", "up");
    window.on_screen();
    window.press("space");
    window.press("cmd-p");
    check_panels(&window, &[], "closed");
}

#[gpui_kit::test]
fn moving_on_or_closing_before_the_file_is_read_opens_no_panel(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.on_screen();
    window.press_only("cmd-p");
    window.press("down");
    assert_ne!(window.preview_file().as_deref(), Some("a.pdf"));
    check_panels(&window, &[], "next file");

    window.go_to("a.pdf", "up");
    window.on_screen();
    window.press_only("cmd-p");
    window.press("space");
    assert!(!window.is_open());
    check_panels(&window, &[], "closed");
}

#[gpui_kit::test]
fn pressing_cmd_p_twice_opens_one_panel(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.on_screen();
    window.press_only("cmd-p");
    window.press("cmd-p");
    check_panels(&window, &[A_PDF], "twice");
}

#[gpui_kit::test]
fn a_file_edited_since_it_was_shown_prints_as_it_is_now(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.all_drawn();
    fs::write(window.path_of("a.pdf"), blank_pdf(11, A4)).unwrap();
    window.press("cmd-p");
    check_panels(&window, &[("a.pdf", 11)], "edited");
    // The column shows the same version.
    window.wait_until(|shown| shown.pages == 11);
}

#[gpui_kit::test]
fn a_file_that_cannot_be_printed_says_why(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.on_screen();
    window.click("expand-preview");
    let path = window.path_of("a.pdf");

    fs::copy(fixture("protected-pdf/no-printing.pdf"), &path).unwrap();
    window.press("cmd-p");
    let (message, _) = window.cx.pending_prompt().unwrap();
    assert_eq!(message, "This PDF doesn't allow printing");
    window.cx.simulate_prompt_answer("OK");
    window.wait_until(|shown| shown.pages == 2);

    fs::write(&path, "not a document").unwrap();
    window.press("cmd-p");
    let (message, _) = window.cx.pending_prompt().unwrap();
    assert_eq!(message, "Couldn't print this file");
    window.cx.simulate_prompt_answer("OK");
    window.wait_until(|shown| shown.failed);
    assert!(fake_panel::take().is_empty());
}
