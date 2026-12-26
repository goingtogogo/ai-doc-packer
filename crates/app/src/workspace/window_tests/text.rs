//! Selecting, searching and links in the preview, with the real keys and mouse.

use gpui_kit::{MouseButton, MouseDownEvent, MouseUpEvent, ScaledPixels};

use super::*;
use crate::preview::test_pdf::text_pdf;
use crate::preview::texts::Count;

const LINES: [&str; 4] = ["one tax form", "two", "three tax", "four"];
/// Where the first page's line is in its PDF, in points from the top left: 40 point Courier
/// letters are 24 wide.
const LINE_LEFT: f32 = 50.0;
const LINE_MIDDLE: f32 = 842.0 - 710.0;
const LETTER: f32 = 24.0;

impl TestWindow {
    /// `a.pdf` has these lines, one on each page.
    fn with_text(cx: &mut TestAppContext, width: f32) -> TestWindow {
        let mut window = TestWindow::with_first_file(cx, width, A4, text_pdf(&LINES));
        window.on_screen();
        window
    }

    /// The left edge of a letter of the first page's line, in the window.
    fn letter(&mut self, number: usize) -> Point<Pixels> {
        self.place(LINE_LEFT + number as f32 * LETTER, LINE_MIDDLE)
    }

    /// Where a place on the first page is in the window: `x` and `y` are in points from the
    /// top left of the upright page.
    pub(super) fn place(&mut self, x: f32, y: f32) -> Point<Pixels> {
        self.place_on("page-0", x, y)
    }

    fn place_on(&mut self, page: &'static str, x: f32, y: f32) -> Point<Pixels> {
        let turned = self.on_screen().turns == 1;
        let page = self.bounds(page);
        let (width, height) = (A4.0 as f32, A4.1 as f32);
        let (x, y, width) = if turned {
            (height - y, x, height)
        } else {
            (x, y, width)
        };
        let points = f32::from(page.size.width) / width;
        page.origin + point(px(x * points), px(y * points))
    }

    /// How many marks are painted over the letters between these two.
    fn marks(&mut self, from: usize, to: usize) -> usize {
        let (from, to) = (self.letter(from), self.letter(to));
        let (length, middle) = ((to - from).magnitude() as f32, from + (to - from) * 0.5);
        self.cx.update(|window, cx| {
            window.render_frame(cx);
            let scale = window.scale_factor();
            let quads = window.painted_quads().into_iter().map(|quad| quad.bounds);
            let over_the_letters = |quad: &Bounds<ScaledPixels>| {
                let [left, top, width, height] = [
                    quad.origin.x,
                    quad.origin.y,
                    quad.size.width,
                    quad.size.height,
                ]
                .map(|side| side.as_f32() / scale);
                let quad = Bounds::new(point(px(left), px(top)), size(px(width), px(height)));
                quad.contains(&middle) && (width.max(height) - length).abs() < 3.0
            };
            quads.filter(over_the_letters).count()
        })
    }

    pub(super) fn drag(&mut self, from: Point<Pixels>, to: Point<Pixels>) {
        self.cx.update(|window, cx| window.drag(from, to, cx));
        self.cx.run_until_parked();
    }

    fn double_click(&mut self, position: Point<Pixels>) {
        for click_count in [1, 2] {
            self.cx.simulate_event(MouseDownEvent {
                button: MouseButton::Left,
                position,
                click_count,
                ..MouseDownEvent::default()
            });
            self.cx.simulate_event(MouseUpEvent {
                button: MouseButton::Left,
                position,
                click_count,
                ..MouseUpEvent::default()
            });
        }
        self.cx.run_until_parked();
    }

    fn texts(&mut self) -> (Option<String>, Option<Count>) {
        self.cx.run_until_parked();
        self.cx.update(|window, cx| {
            window.render_frame(cx);
            self.workspace.read(cx).preview.read(cx).text_on_screen()
        })
    }

    /// Waits for the thread that reads the text.
    fn wait_for_text(
        &mut self,
        what: &str,
        ready: impl Fn(&Option<String>, Option<Count>) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let (selected, count) = self.texts();
            if ready(&selected, count) {
                return;
            }
            assert!(Instant::now() < deadline, "{what}: {selected:?} {count:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn wait_for_selection(&mut self, text: &str) {
        self.wait_for_text(text, |selected, _| selected.as_deref() == Some(text));
    }

    pub(super) fn wait_for_count(&mut self, wanted: Option<Count>) {
        self.wait_for_text("the search", |_, count| count == wanted);
    }

    pub(super) fn type_text(&mut self, text: &str) {
        for key in text.chars() {
            let key = if key == ' ' {
                "space".into()
            } else {
                key.to_string()
            };
            self.press(&key);
        }
    }

    /// Waits for the links of the first page, then clicks one.
    fn click_link(&mut self, name: &'static str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            self.cx.run_until_parked();
            self.cx.update(|window, cx| window.render_frame(cx));
            if self.cx.debug_bounds(name).is_some() {
                return self.click_middle(name);
            }
            assert!(Instant::now() < deadline, "no {name}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn focus_list(&mut self) {
        let workspace = self.workspace.clone();
        self.cx.update(|window, cx| {
            let list = workspace.read(cx).file_list.clone();
            list.update(cx, |list, cx| list.focus(window, cx))
        });
        self.cx.run_until_parked();
    }

    fn copied(&self) -> Option<String> {
        self.cx.read_from_clipboard()?.text()
    }
}

#[gpui_kit::test]
fn a_drag_selects_text_and_cmd_c_copies_it(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_text(cx, WIDE);
    for expanded in [false, true] {
        if expanded {
            window.click("expand-preview");
            window.on_screen();
        }
        let (from, to) = (window.letter(4), window.letter(7));
        window.drag(from, to);
        window.wait_for_selection("tax");
        window.press("cmd-c");
        assert_eq!(window.copied().as_deref(), Some("tax"));
        assert_eq!(window.marks(4, 7), 1);

        // A click clears it, and then there is nothing to copy.
        window
            .cx
            .write_to_clipboard(gpui_kit::ClipboardItem::new_string("before".into()));
        window.cx.simulate_click(to, Modifiers::default());
        assert_eq!(window.texts().0, None);
        assert_eq!(window.marks(4, 7), 0);
        window.press("cmd-c");
        assert_eq!(window.copied().as_deref(), Some("before"));
    }
}

#[gpui_kit::test]
fn cmd_c_copies_the_selected_text_after_expanding(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_text(cx, WIDE);
    let (from, to) = (window.letter(4), window.letter(7));
    window.drag(from, to);
    window.wait_for_selection("tax");
    window.click("expand-preview");
    assert!(window.is_expanded());
    window.press("cmd-c");
    assert_eq!(window.copied().as_deref(), Some("tax"));

    // The list and the chat may have the keyboard, and both are hidden then.
    window.press("escape");
    for in_the_chat in [false, true] {
        if in_the_chat {
            window.press("cmd-k");
        } else {
            window.focus_list();
        }
        window.click("expand-preview");
        assert!(window.preview_has_keyboard(), "{in_the_chat}");
        window.press("escape");
    }
}

#[gpui_kit::test]
fn a_selection_stays_on_its_page_and_follows_a_turn_and_zoom(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_text(cx, WIDE);
    let from = window.letter(4);
    // Let go over the chat, below the first page.
    window.drag(from, point(px(WIDE - 40.0), px(780.0)));
    window.wait_for_selection("tax form");

    window.press("cmd-r");
    window.press("cmd-=");
    window.press("cmd-0");
    assert_eq!(window.texts().0.as_deref(), Some("tax form"));
    assert_eq!(window.marks(4, 12), 1);
    // On the turned page the line goes down, near the right edge.
    let (from, to) = (window.letter(0), window.letter(3));
    assert!(from.x == to.x && from.y < to.y);
    window.drag(from, to);
    window.wait_for_selection("one");
    assert_eq!(window.marks(0, 3), 1);
}

#[gpui_kit::test]
fn a_double_click_selects_the_word(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_text(cx, WIDE);
    let at = window.letter(9) + point(px(2.0), px(0.0));
    window.double_click(at);
    window.wait_for_selection("form");
}

#[gpui_kit::test]
fn a_double_click_selects_the_word_when_the_hand_moves(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_text(cx, WIDE);
    let position = window.letter(9) + point(px(2.0), px(0.0));
    window.cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position,
        click_count: 2,
        ..MouseDownEvent::default()
    });
    for step in 1..5 {
        let to = position + point(px(step as f32), px(0.0));
        window
            .cx
            .simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    }
    window.wait_for_selection("form");
    window.rest();
    assert_eq!(window.texts().0.as_deref(), Some("form"));
}

/// Zoomed in, the match is off the screen until the search goes to it.
#[gpui_kit::test]
fn a_match_is_marked_and_comes_into_view_on_a_turned_page(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_text(cx, WIDE);
    window.press("cmd-r");
    for _ in 0..6 {
        window.press("cmd-=");
    }
    window.press("end");
    assert!(window.on_screen().page > 1);
    window.press("cmd-f");
    window.type_text("one tax");
    window.wait_for_count(Some(Count::Matches(1, 1)));
    // The mark and the line around it, as it is the one Enter is on.
    assert!(window.marks(0, 7) > 1);
}

#[gpui_kit::test]
fn a_search_starts_at_the_page_in_view(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_text(cx, WIDE);
    let view = window.bounds("pages-view");
    let first_page = |window: &mut TestWindow| {
        window.on_screen();
        window.cx.debug_bounds("page-0")
    };
    while first_page(&mut window).is_some_and(|page| page.intersects(&view)) {
        window.press("pagedown");
    }
    window.press("cmd-f");
    window.paste("tax");
    window.wait_for_count(Some(Count::Matches(2, 2)));
    // The "a" of "three tax".
    let found = window.place_on("page-2", LINE_LEFT + 7.5 * LETTER, LINE_MIDDLE);
    assert!(window.bounds("pages-view").contains(&found));
}

/// Page 1 is still in view, but the count names page 2.
#[gpui_kit::test]
fn a_search_starts_at_the_first_page_in_view(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_text(cx, WIDE);
    window.press("cmd--");
    window.press("cmd--");
    let height = window.bounds("page-0").size.height;
    window.scroll_down(f32::from(height) * 0.7);
    assert_eq!(window.on_screen().page, 2);
    window.press("cmd-f");
    window.paste("tax");
    window.wait_for_count(Some(Count::Matches(1, 2)));
}

#[gpui_kit::test]
fn cmd_f_finds_text_and_enter_goes_to_the_next_match(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_text(cx, WIDE);
    window.press("cmd-f");
    window.wait_for_count(Some(Count::NothingTyped));
    window.type_text("tax");
    window.wait_for_count(Some(Count::Matches(1, 2)));
    assert_eq!(window.on_screen().page, 1);
    window.press("enter");
    window.wait_for_count(Some(Count::Matches(2, 2)));
    assert_eq!(window.on_screen().page, 3);
    window.press("enter");
    window.wait_for_count(Some(Count::Matches(1, 2)));
    assert_eq!(window.on_screen().page, 1);
    window.press("shift-enter");
    window.wait_for_count(Some(Count::Matches(2, 2)));
    assert_eq!(window.on_screen().page, 3);

    window.type_text("i");
    window.wait_for_count(Some(Count::NoMatches));
}

/// Space, `/` and Enter would close the column, go to the list's search or rename a file.
#[gpui_kit::test]
fn every_letter_goes_to_the_search_box(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_text(cx, WIDE);
    for place in ["beside the list", "expanded", "small"] {
        match place {
            "expanded" => window.click("expand-preview"),
            "small" => {
                window.press("escape");
                window.resize(SMALL);
            }
            _ => {}
        }
        window.on_screen();
        // The search starts at the page in view.
        window.press("home");
        window.press("cmd-f");
        window.type_text("e tax");
        window.wait_for_count(Some(Count::Matches(1, 2)));
        window.press("down");
        window.press("enter");
        window.wait_for_count(Some(Count::Matches(2, 2)));
        window.type_text("/");
        window.wait_for_count(Some(Count::NoMatches));
        assert!(window.is_open(), "{place}");
        assert_eq!(window.preview_file().as_deref(), Some("a.pdf"), "{place}");

        // Esc shuts only the box, and the page has the keyboard.
        window.press("escape");
        assert_eq!(window.texts().1, None, "{place}");
        assert!(window.is_open() && window.preview_has_keyboard(), "{place}");
        assert_eq!(window.is_expanded(), place == "expanded");
    }
}

#[gpui_kit::test]
fn cmd_f_works_from_the_chat_and_esc_from_the_list(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_text(cx, WIDE);
    window.press("cmd-k");
    window.press("cmd-f");
    window.type_text("two");
    window.wait_for_count(Some(Count::Matches(1, 1)));
    window.press("escape");
    window.press("cmd-f");
    // The words from before are gone.
    window.wait_for_count(Some(Count::NothingTyped));

    window.focus_list();
    window.press("escape");
    assert_eq!(window.texts().1, None);
    assert!(window.is_open() && window.list_has_keyboard());

    window.press("escape");
    assert!(!window.is_open());
    window.press("cmd-f");
    assert_eq!(window.texts().1, None);
}

#[gpui_kit::test]
fn the_next_file_has_no_selection_and_no_search(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_text(cx, WIDE);
    let (from, to) = (window.letter(4), window.letter(7));
    window.drag(from, to);
    window.wait_for_selection("tax");
    window.press("cmd-f");
    window.type_text("tax");
    window.wait_for_count(Some(Count::Matches(1, 2)));

    // Not a click on the page, as that clears the selection too.
    window.focus_list();
    assert_eq!(window.texts().0.as_deref(), Some("tax"));
    window.go_to("b.pdf", "down");
    assert_eq!(window.texts(), (None, None));
    window.on_screen();
    assert_eq!(window.texts(), (None, None));
}

#[gpui_kit::test]
fn when_the_file_breaks_the_search_box_closes(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_text(cx, WIDE);
    window.press("cmd-f");
    window.type_text("tax");
    window.wait_for_count(Some(Count::Matches(1, 2)));
    fs::write(window.path_of("a.pdf"), "not a document").unwrap();
    window.press("cmd-=");
    window.wait_until(|shown| shown.failed);
    assert_eq!(window.texts().1, None);
    // As when Esc closes the box.
    assert!(window.preview_has_keyboard() && !window.list_has_keyboard());
    // There is nothing to search.
    window.press("cmd-f");
    assert_eq!(window.texts().1, None);
}

#[gpui_kit::test]
fn an_edited_file_is_searched_again(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_text(cx, WIDE);
    window.press("cmd-f");
    window.type_text("tax");
    window.wait_for_count(Some(Count::Matches(1, 2)));

    let edited = text_pdf(&["one", "tax tax", "tax"]);
    fs::write(window.path_of("a.pdf"), edited).unwrap();
    window.press("cmd-=");
    window.wait_for_count(Some(Count::Matches(1, 3)));
}

#[gpui_kit::test]
fn a_web_or_email_link_opens_only_after_a_yes(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_text(cx, WIDE);
    for (link, app, address) in [
        ("link-0", "browser", "https://example.com/a?b=1"),
        ("link-1", "mail app", "mailto:someone@example.com"),
    ] {
        let before = window.cx.opened_url();
        window.click_link(link);
        let (question, detail) = window.cx.pending_prompt().unwrap();
        assert!(question.contains(app), "{question}");
        assert_eq!(detail, address);
        assert_eq!(window.cx.opened_url(), before);
        window.cx.simulate_prompt_answer("Cancel");
        window.cx.run_until_parked();
        assert_eq!(window.cx.opened_url(), before);

        window.click_link(link);
        window.cx.simulate_prompt_answer("Open");
        window.cx.run_until_parked();
        assert_eq!(window.cx.opened_url().as_deref(), Some(address));
    }
}

#[gpui_kit::test]
fn a_link_inside_the_file_goes_to_its_page(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_text(cx, WIDE);
    window.click_link("link-2");
    assert_eq!(window.on_screen().page, 3);
    assert!(!window.cx.has_pending_prompt());
}

#[gpui_kit::test]
fn a_link_lies_over_its_place_on_the_page(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_text(cx, WIDE);
    window.click_link("link-0");
    window.cx.simulate_prompt_answer("Cancel");
    for turned in [false, true] {
        if turned {
            window.press("cmd-r");
        }
        // It is 100 by 50 points, 50 from the left and 292 from the top.
        let (from, to) = (window.place(50.0, 292.0), window.place(150.0, 342.0));
        let expected = Bounds::from_corners(from.min(&to), from.max(&to));
        let link = window.bounds("link-0");
        for (is, should) in [
            (link.left(), expected.left()),
            (link.top(), expected.top()),
            (link.right(), expected.right()),
            (link.bottom(), expected.bottom()),
        ] {
            assert!(
                (is - should).abs() < px(2.0),
                "{link:?} is not {expected:?}"
            );
        }
    }
}

#[gpui_kit::test]
fn a_drag_that_starts_on_a_link_does_not_open_it(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_text(cx, WIDE);
    window.click_link("link-0");
    window.cx.simulate_prompt_answer("Cancel");
    window.cx.run_until_parked();
    let link = window.bounds("link-0");
    window.drag(link.origin + point(px(3.0), px(3.0)), link.center());
    assert!(!window.cx.has_pending_prompt());
}
