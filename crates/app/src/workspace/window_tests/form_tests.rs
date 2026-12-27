//! Filling in a form in the preview and saving a copy, with the real keys, mouse and PDFKit.

use doc_packer_core::preview::{BoxId, BoxKind, PreviewFile};

use super::*;
use crate::preview::TEXT_REFUSED;
use crate::preview::form::{BoxNow, Made};
use crate::preview::print::fake_panel;
use crate::preview::test_pdf::{form_pdf, long_form_pdf};
use crate::preview::texts::Count;

pub(super) const NAME: &str = "box-0-0";
const TICK: &str = "box-0-1";
const CHOICE: &str = "box-0-2";
const SHORT: &str = "box-0-3";
const LONG: &str = "box-0-4";
const ANSWER: &str = "box-0-5";

pub(super) const QUESTION: &str = "Save a copy of this form?";

impl TestWindow {
    /// `a.pdf` is a form, and its boxes are known.
    pub(super) fn with_form(cx: &mut TestAppContext, width: f32) -> TestWindow {
        let mut window = TestWindow::with_first_file(cx, width, A4, form_pdf());
        window.wait_for("the boxes", |window| window.boxes().len() == 6);
        window
    }

    pub(super) fn boxes(&mut self) -> Vec<String> {
        self.boxes_on(0)
    }

    fn boxes_on(&mut self, page: usize) -> Vec<String> {
        self.cx
            .update(|_, cx| self.workspace.read(cx).preview.read(cx).boxes_on(page))
    }

    pub(super) fn is_unsaved(&mut self) -> bool {
        self.cx
            .update(|_, cx| self.workspace.read(cx).has_unsaved_form(cx))
    }

    fn is_drawn_filled(&mut self) -> bool {
        self.cx
            .update(|_, cx| self.workspace.read(cx).preview.read(cx).is_drawn_filled())
    }

    /// As when the folder watcher or a new index run says that something changed.
    fn look_again(&mut self) {
        self.cx.update(|_, cx| {
            let preview = self.workspace.read(cx).preview.clone();
            preview.update(cx, |preview, cx| {
                preview.keep_only(&[]);
                preview.look_again(cx)
            })
        });
        self.cx.run_until_parked();
    }

    fn type_name(&mut self, name: &str) {
        self.click_middle(NAME);
        self.type_text(name);
    }

    fn answer(&mut self, answer: &str) {
        let (question, _) = self.cx.pending_prompt().expect("a question");
        assert_eq!(question, QUESTION);
        self.cx.simulate_prompt_answer(answer);
        self.cx.run_until_parked();
    }

    fn is_in_view(&mut self, name: &'static str) -> bool {
        self.cx.update(|window, cx| window.render_frame(cx));
        let place = self.cx.debug_bounds(name);
        let pages = self.bounds("pages-view");
        place.is_some_and(|place| pages.contains(&place.center()))
    }

    pub(super) fn scroll_down(&mut self, far: f32) {
        let position = self.page_middle();
        self.cx.simulate_event(gpui_kit::ScrollEvent {
            position,
            delta: gpui_kit::ScrollDelta::Pixels(point(px(0.0), px(-far))),
            ..Default::default()
        });
        self.cx.run_until_parked();
    }

    fn quits(&mut self) -> usize {
        self.cx.update(|_, cx| cx.global::<Quits>().0)
    }

    fn undo_is_empty(&mut self) -> bool {
        self.cx.update(|_, cx| {
            let library = self.workspace.read(cx).library.read(cx);
            library.last_action().is_none()
        })
    }

    fn rename_b(&mut self) {
        self.rename("b.pdf", "c.pdf");
        assert!(self.files().contains(&"c.pdf".to_string()));
    }

    /// An index run, and the list with what it found.
    pub(super) fn index_again(&mut self) {
        let app_dir = self._dirs[1].path().to_path_buf();
        let folders = vec![self._dirs[0].path().canonicalize().unwrap()];
        run_index(&db_path(&app_dir), &folders, &IndexJob::default(), None).unwrap();
        self.cx.update(|_, cx| {
            let library = self.workspace.read(cx).library.clone();
            library.update(cx, |library, cx| library.load_rows(cx));
        });
        self.wait_until(|_| true);
    }

    fn save(&mut self) {
        self.cx.update(|window, cx| window.render_frame(cx));
        self.click("save-filled");
        self.wait_for("the copy", |window| !window.is_unsaved());
    }

    /// The names of the files next to `a.pdf`.
    fn files(&self) -> Vec<String> {
        let folder = self.path_of("a.pdf");
        let files = fs::read_dir(folder.parent().unwrap()).unwrap();
        let mut names: Vec<_> = files
            .map(|file| file.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// The text in the first box of a PDF on disk.
    fn saved_name(&self, file: &str) -> String {
        name_in(&fs::read(self.path_of(file)).unwrap())
    }

    fn original_is_untouched(&self) -> bool {
        fs::read_to_string(self.path_of("a.pdf")).unwrap() == form_pdf()
    }
}

fn name_in(pdf: &[u8]) -> String {
    let boxes = PreviewFile::from_pdf(pdf).unwrap().form_boxes(0);
    match &boxes[0].kind {
        BoxKind::Text { value, .. } => value.clone(),
        _ => panic!("the first box is a text box"),
    }
}

const ONLY_THE_FILES: [&str; 3] = ["a.pdf", "b.pdf", "visa"];

#[gpui_kit::test]
fn while_typing_in_a_box_every_key_is_for_the_box(cx: &mut TestAppContext) {
    for expanded in [false, true] {
        let mut window = TestWindow::with_form(cx, WIDE);
        if expanded {
            window.click("expand-preview");
        }
        window.type_name("a /b");
        assert_eq!(window.boxes()[0], "a /b");
        for key in ["down", "up", "left", "home", "end", "pagedown", "backspace"] {
            window.press(key);
        }
        assert_eq!(window.boxes()[0], "a /");
        window.press("cmd-a");
        window.press("cmd-x");
        assert_eq!(window.boxes()[0], "");
        window.press("cmd-v");
        window.press("cmd-v");
        assert_eq!(window.boxes()[0], "a /a /");
        window.press("cmd-z");
        assert_eq!(window.boxes()[0], "a /");
        assert_eq!(window.preview_file().as_deref(), Some("a.pdf"));
        assert!(!window.cx.has_pending_prompt());

        // Esc leaves the box, then does what it did before.
        window.press("escape");
        assert!(window.preview_has_keyboard());
        assert!(window.is_open() && window.is_expanded() == expanded);
        window.press("x");
        assert_eq!(window.boxes()[0], "a /");
        window.press("escape");
        if expanded {
            assert!(!window.is_expanded() && !window.cx.has_pending_prompt());
        } else {
            window.answer("Cancel");
        }
        assert!(window.is_open());
    }
}

#[gpui_kit::test]
fn ticks_choices_and_texts_go_into_the_copy_and_never_into_the_original(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.type_name("Jordan");
    window.press("enter");
    window.press("x"); // the box is closed, so this is for nobody
    window.click_middle(TICK);
    window.click_middle(ANSWER);
    // An answer can't be taken back, a tick can.
    window.click_middle(ANSWER);
    window.click_middle(CHOICE);
    window.press("down");
    window.press("down");
    window.press("enter");
    window.click_middle(SHORT);
    window.type_text("abcd");
    window.click_middle(LONG);
    window.type_text("x");
    window.press("enter");
    window.type_text("y");
    let filled = ["Jordan", "✓", "green", "abc", "x\ny", "✓"];
    assert_eq!(window.boxes(), filled);
    window.save();
    assert_eq!(window.files(), ["a (filled).pdf", "a.pdf", "b.pdf", "visa"]);
    assert!(window.original_is_untouched());

    // The boxes read back from the filled PDF say the same.
    let copy = fs::read(window.path_of("a (filled).pdf")).unwrap();
    let boxes = PreviewFile::from_pdf(&copy).unwrap().form_boxes(0);
    let words = boxes.iter().map(|form_box| {
        crate::preview::in_words(&BoxNow {
            form_box,
            newer: None,
            covers_page: false,
            refused: false,
        })
    });
    assert_eq!(words.collect::<Vec<_>>(), filled);

    window.click_middle(TICK);
    assert_eq!(window.boxes()[1], "");
    assert!(window.is_unsaved());
    window.save();
    assert_eq!(window.files().len(), 5, "{:?}", window.files());
    assert_eq!(window.saved_name("a (filled).pdf"), "Jordan");
}

#[gpui_kit::test]
fn going_to_another_file_asks_first(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.type_name("Jordan");
    window.press("escape");
    window.press("down");
    window.answer("Cancel");
    assert_eq!(window.preview_file().as_deref(), Some("a.pdf"));
    assert_eq!(window.boxes()[0], "Jordan");
    // The list is back on the form, so the same key asks again.
    window.press("down");
    window.answer("Discard");
    window.wait_until(|_| true);
    assert_ne!(window.preview_file().as_deref(), Some("a.pdf"));
    assert!(!window.is_unsaved());
    assert_eq!(window.files(), ONLY_THE_FILES);

    window.go_to("a.pdf", "up");
    window.wait_for("the boxes", |window| window.boxes().len() == 6);
    assert_eq!(window.boxes()[0], "");
    window.type_name("Sam");
    window.press("escape");
    window.press("down");
    window.answer("Save a copy");
    window.wait_for("the next file", |window| {
        window.preview_file().as_deref() != Some("a.pdf")
    });
    assert_eq!(window.saved_name("a (filled).pdf"), "Sam");
    assert!(window.original_is_untouched());
}

#[gpui_kit::test]
fn closing_the_column_the_window_or_the_app_asks_first(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    assert!(window.cx.simulate_close());
    window.type_name("Jordan");
    // Still in the box: what is typed so far counts.
    assert!(!window.cx.simulate_close());
    window.answer("Cancel");
    window.press("cmd-q");
    assert!(window.cx.has_pending_prompt());
    // One question at a time.
    assert!(!window.cx.simulate_close());
    window.answer("Cancel");
    assert!(!window.cx.has_pending_prompt());

    window.press("escape");
    for key in ["space", "escape"] {
        window.press(key);
        window.answer("Cancel");
        assert!(window.is_open(), "{key}");
    }
    window.click("close-preview");
    window.answer("Save a copy");
    window.wait_for("the column to close", |window| !window.is_open());
    assert_eq!(window.saved_name("a (filled).pdf"), "Jordan");
    assert!(window.cx.simulate_close());
}

#[gpui_kit::test]
fn the_app_quits_at_once_unless_a_form_is_unsaved(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    // As the Dock and logging out do it.
    let dock_quit = |window: &mut TestWindow| {
        window.cx.cx.update(|cx| cx.dispatch_action(&Quit));
        window.cx.run_until_parked();
    };
    window.press("cmd-q");
    assert_eq!(window.quits(), 1);
    dock_quit(&mut window);
    assert_eq!(window.quits(), 2);
    assert!(!window.cx.has_pending_prompt());

    window.click_middle(TICK);
    window.press("cmd-q");
    window.answer("Cancel");
    dock_quit(&mut window);
    window.answer("Cancel");
    assert_eq!(window.quits(), 2);
}

#[gpui_kit::test]
fn print_has_what_was_typed_so_far(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.type_name("Jordan");
    window.press("cmd-p");
    window.wait_for("the panel", |_| !fake_panel::take().is_empty());
    assert_eq!(name_in(&fake_panel::last_pdf()), "Jordan");
    assert!(window.original_is_untouched());
}

#[gpui_kit::test]
fn an_edit_or_a_delete_on_disk_does_not_take_the_values(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.click_middle(TICK);
    window.wait_for("the picture", |window| window.is_drawn_filled());
    let path = window.path_of("a.pdf");
    fs::write(&path, blank_pdf(1, A4)).unwrap();
    window.look_again();
    assert_eq!(window.boxes()[1], "✓");
    assert_eq!(window.on_screen().missing, 0);
    window.type_name("Jordan");
    window.press("escape");
    fs::remove_file(&path).unwrap();
    window.look_again();
    window.save();
    assert_eq!(window.saved_name("a (filled).pdf"), "Jordan");
}

#[gpui_kit::test]
fn undo_in_a_form_never_reaches_the_files(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.rename_b();
    window.type_name("ab");
    for _ in 0..5 {
        window.press("cmd-z");
    }
    window.rest();
    assert_eq!(window.boxes()[0], "");

    // After a tick the keyboard is on the page.
    window.click_middle(TICK);
    window.press("cmd-z");
    window.rest();
    assert!(window.files().contains(&"c.pdf".to_string()));
    assert_eq!(window.boxes()[1], "✓");
}

/// Without care the page would take this for the start of a text selection.
#[gpui_kit::test]
fn a_click_ticks_the_box_even_if_the_hand_moves(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    let tick = window.bounds(TICK);
    window.drag(tick.origin + point(px(3.0), px(3.0)), tick.center());
    assert_eq!(window.boxes()[1], "✓");
}

/// Nothing may be lost when the copy can't be saved.
#[gpui_kit::test]
fn a_copy_that_cannot_be_saved_keeps_the_form_open(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.click_middle(TICK);
    let folder = window.path_of("a.pdf").parent().unwrap().to_path_buf();
    let set_mode = |mode| {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&folder, fs::Permissions::from_mode(mode)).unwrap();
    };
    set_mode(0o555);
    window.press("space");
    window.answer("Save a copy");
    window.wait_for("the message", |window| {
        window.status().contains("not saved")
    });
    set_mode(0o755);
    assert!(window.is_open() && window.is_unsaved());

    // Another file action is running when the user presses the button.
    let action = FileAction::SetType {
        file: window.path_of("b.pdf"),
        doc_type: doc_packer_core::types::DocType::Passport,
    };
    window.cx.update(|window_, cx| {
        let library = window.workspace.read(cx).library.clone();
        library.update(cx, |library, cx| library.run_file_action(action, cx));
        window.workspace.update(cx, |workspace, cx| {
            workspace.save_filled_copy(None, window_, cx)
        });
    });
    assert!(window.status().contains("save it again in a moment"));
    window.wait_for("the other action", |window| !window.is_acting());
    assert_eq!(window.files(), ONLY_THE_FILES);
    assert!(window.is_unsaved());

    window.press("space");
    window.answer("Save a copy");
    window.wait_for("the column to close", |window| !window.is_open());
    assert_eq!(window.files().len(), 4);
}

/// It holds the only copy of what was typed. The same key press must not go on to the rename.
#[gpui_kit::test]
fn undo_keeps_the_filled_copy_and_the_next_one_undoes_the_rename(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.rename_b();
    window.type_name("Jordan");
    window.press("escape");
    window.save();
    window.press("cmd-z");
    window.wait_for("the message", |window| {
        window.status().contains("delete it in Finder")
    });
    window.wait_for("the undo", |window| !window.is_acting());
    let files = ["a (filled).pdf", "a.pdf", "c.pdf", "visa"];
    assert_eq!(window.files(), files);
    assert!(!window.is_unsaved());
    window.press("cmd-z");
    window.wait_for("the undo", |window| !window.is_acting());
    let files = ["a (filled).pdf", "a.pdf", "b.pdf", "visa"];
    assert_eq!(window.files(), files);
    assert!(window.undo_is_empty());
}

#[gpui_kit::test]
fn a_box_lies_over_its_place_on_the_page(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    for turned in [false, true] {
        if turned {
            window.press("cmd-r");
        }
        let (from, to) = (window.place(50.0, 200.0), window.place(250.0, 220.0));
        let expected = Bounds::from_corners(from.min(&to), from.max(&to));
        let tick = window.bounds(TICK);
        let far = (tick.origin - expected.origin).magnitude();
        let far = far.max((tick.bottom_right() - expected.bottom_right()).magnitude());
        assert!(far < 3.0, "{tick:?} is not {expected:?}");
    }
    // The one being typed in is large enough to read, and inside the page.
    window.click_middle(NAME);
    let (page, name) = (window.bounds("page-0"), window.bounds(NAME));
    assert!(name.size.width >= px(140.0) && name.size.height >= px(28.0));
    assert!(page.contains(&name.origin) && page.contains(&name.bottom_right()));
}

#[gpui_kit::test]
fn leaving_a_box_with_the_mouse_keeps_what_was_typed(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.type_name("Jordan");
    window.click_page();
    assert!(window.preview_has_keyboard());
    window.press("x");
    assert_eq!(window.boxes()[0], "Jordan");
    window.wait_for("the picture", |window| window.is_drawn_filled());

    // A box that is only looked at changes nothing.
    let mut window = TestWindow::with_form(cx, WIDE);
    window.click_middle(NAME);
    window.press("escape");
    assert!(!window.is_unsaved());
    window.press("space");
    assert!(!window.is_open());
}

/// The list would take the keys: letters search, and Enter renames the original.
#[gpui_kit::test]
fn a_box_scrolled_out_of_view_keeps_the_keyboard(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_first_file(cx, WIDE, A4, long_form_pdf(10));
    window.wait_for("the boxes", |window| !window.boxes().is_empty());
    window.click_middle(NAME);
    window.type_text("ab");
    window.scroll_down(6000.0);
    assert!(window.bounds(NAME).bottom() < px(0.0));
    window.type_text("cd");
    assert_eq!(window.boxes()[0], "abcd");
    assert!(window.is_in_view(NAME));
    window.scroll_down(6000.0);
    window.press("enter");
    window.type_text("zz");
    window.press("enter");
    assert_eq!(window.files(), ONLY_THE_FILES);
    assert_eq!(window.boxes()[0], "abcd");
}

#[gpui_kit::test]
fn tab_goes_from_box_to_box(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.click("expand-preview"); // large pages, so the next one is out of view
    assert!(!window.is_in_view("box-1-0"));
    window.type_name("ab");
    window.press("tab");
    window.type_text("cd");
    window.press("tab");
    window.type_text("ef");
    // The last one is on the next page. After it Tab does nothing, and it is no text.
    window.press("tab");
    assert!(window.is_in_view("box-1-0"));
    window.type_text("g");
    window.press("tab");
    window.type_text("h");
    let boxes = window.boxes();
    assert_eq!([&*boxes[0], &*boxes[3], &*boxes[4]], ["ab", "cd", "ef"]);
    assert_eq!(window.boxes_on(1), ["gh"]);
    window.press("shift-tab");
    window.press("shift-tab");
    window.press("shift-tab");
    window.type_text("i");
    assert_eq!(window.boxes()[0], "abi");
    assert!(window.is_in_view(NAME));
}

#[gpui_kit::test]
fn cmd_enter_in_a_box_does_not_apply(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.click("expand-preview");
    for name in [NAME, LONG] {
        window.click_middle(name);
        window.press("cmd-enter");
        // Apply leaves the expanded preview, so the user sees the chat.
        assert!(window.is_expanded(), "{name}");
    }
}

/// As in text copied out of a PDF.
#[gpui_kit::test]
fn letters_no_pdf_can_hold_do_not_empty_the_box(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.click_middle(NAME);
    window.paste("\u{feff}Jor\u{c}dan");
    assert_eq!(window.boxes()[0], "Jor dan");
    // Cleaning the text drops the box's undo steps, as they no longer fit it.
    window.press("cmd-z");
    assert_eq!(window.boxes()[0], "Jor dan");
    window.click_middle(LONG);
    window.type_text("é");
    window.paste("a\u{1}b\r\nc");
    assert_eq!(window.boxes()[4], "éa b\nc");
    window.press("cmd-z");
    assert_eq!(window.boxes()[4], "éa b\nc");
    window.save();
    assert_eq!(window.saved_name("a (filled).pdf"), "Jor dan");
}

/// Space and Return press what has the keyboard, by GPUI's own rule for macOS: the first button
/// gets Return, and the last one that isn't a `PromptButton::cancel` gets Space.
#[test]
fn no_key_discards_the_form_by_accident() {
    use gpui_kit::PromptButton;
    for answers in [
        crate::workspace::unsaved_form::form_answers(),
        crate::workspace::unsaved_form::waiting_answers(),
    ] {
        let has_keyboard = answers
            .iter()
            .rfind(|answer| !matches!(answer, PromptButton::Cancel(_)));
        assert_eq!(has_keyboard.unwrap().label().as_ref(), "Cancel");
        let first = answers[0].label();
        assert!(!["Discard", "Quit now"].contains(&first.as_ref()));
    }
}

#[gpui_kit::test]
fn a_form_deleted_on_disk_does_not_ask_by_itself(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.click_middle(TICK);
    fs::remove_file(window.path_of("a.pdf")).unwrap();
    window.index_again();
    assert!(!window.cx.has_pending_prompt());
    assert_eq!(window.preview_file().as_deref(), Some("a.pdf"));
    assert!(window.is_unsaved());
    window.index_again();
    assert!(!window.cx.has_pending_prompt());

    // The user's own step still asks.
    window.press("escape");
    window.answer("Save a copy");
    window.wait_for("the column to close", |window| !window.is_open());
    assert!(window.files().contains(&"a (filled).pdf".to_string()));
}

/// The first value must have something to go into.
#[gpui_kit::test]
fn an_edit_on_disk_right_before_the_first_value_loses_nothing(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    fs::write(window.path_of("a.pdf"), blank_pdf(1, A4)).unwrap();
    window.click_middle(TICK);
    window.look_again();
    window.wait_for("the picture", |window| window.is_drawn_filled());
    assert_eq!(window.boxes()[1], "✓");
    assert!(window.is_unsaved());
    window.save();
    let copy = fs::read(window.path_of("a (filled).pdf")).unwrap();
    assert_eq!(PreviewFile::from_pdf(&copy).unwrap().form_boxes(0).len(), 6);
}

#[gpui_kit::test]
fn a_text_that_cannot_go_in_stays_and_is_never_left_out_of_a_copy(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.type_name("Jordan");
    window.cx.update(|window_, cx| {
        let preview = window.workspace.read(cx).preview.clone();
        preview.update(cx, |preview, cx| {
            let (_, form) = preview.filled_copy(window_, cx).unwrap();
            let made = Made {
                filled: None,
                refused: vec![BoxId { page: 0, index: 0 }],
            };
            preview.form_made(&form.values, made, cx);
        });
    });
    assert_eq!(window.boxes()[0], "Jordan");
    window.press("cmd-p");
    let message = window.cx.pending_prompt().expect("a message");
    assert_eq!(message, ("Nothing was printed".into(), TEXT_REFUSED.into()));
    window.cx.simulate_prompt_answer("OK");
    window.press("cmd-q");
    window.answer("Save a copy");
    assert!(window.status().ends_with(TEXT_REFUSED));
    assert_eq!(window.files(), ONLY_THE_FILES);
    assert_eq!(window.quits(), 0);
    window.type_name(" B");
    window.press("escape");
    window.save();
    assert_eq!(window.saved_name("a (filled).pdf"), "Jordan B");
}

#[gpui_kit::test]
fn quitting_goes_on_after_the_answer(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.click_middle(TICK);
    window.press("cmd-q");
    window.answer("Discard");
    assert_eq!(window.quits(), 1);

    let mut window = TestWindow::with_form(cx, WIDE);
    window.click_middle(TICK);
    window.press("cmd-q");
    window.answer("Save a copy");
    window.wait_for("the quit", |window| window.quits() == 1);
    assert_eq!(window.files().len(), 4);

    // It is not forgotten if another question is open already.
    let mut window = TestWindow::with_form(cx, WIDE);
    window.click_middle(TICK);
    window.press("space");
    assert!(!window.cx.simulate_close());
    window.answer("Save a copy");
    window.wait_for("the quit", |window| window.quits() == 1);
}

impl TestWindow {
    /// Starts to save, and stops before anything of it has run.
    fn start_saving(&mut self) {
        self.cx.update(|window, cx| {
            self.workspace.update(cx, |workspace, cx| {
                workspace.save_filled_copy(None, window, cx)
            })
        });
    }

    /// ⌘Q without waiting for the save, as if the disk was slow.
    fn quit_at_once(&mut self) {
        self.cx.update(|window, cx| {
            self.workspace.update(cx, |workspace, cx| {
                workspace.ask_about_form(Leave::Quit, window, cx)
            })
        });
    }
}

#[gpui_kit::test]
fn quitting_during_a_save_waits_for_it(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.click_middle(TICK);
    window.start_saving();
    window.quit_at_once();
    assert!(window.status().contains("press ⌘Q again"));
    // The list changes meanwhile. The quit still counts.
    window.cx.update(|window_, cx| {
        window.workspace.update(cx, |workspace, cx| {
            workspace.ask_about_form(Leave::File, window_, cx)
        })
    });
    assert_eq!(window.quits(), 0);
    window.wait_for("the quit", |window| window.quits() == 1);
    assert_eq!(window.files().len(), 4);
}

#[gpui_kit::test]
fn a_save_that_hangs_does_not_block_quitting(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.click_middle(TICK);
    let hang = |workspace: &mut Workspace, _: &mut Context<Workspace>| workspace.save_for_ever();
    window.cx.update(|_, cx| window.workspace.update(cx, hang));
    let answer = |window: &mut TestWindow, answer: &str| {
        window.press("cmd-q");
        let (question, _) = window.cx.pending_prompt().expect("a question");
        assert!(question.contains("still being saved"));
        window.cx.simulate_prompt_answer(answer);
        window.cx.run_until_parked();
    };
    window.press("cmd-q");
    assert!(window.status().contains("press ⌘Q again"));
    answer(&mut window, "Wait, then quit");
    answer(&mut window, "Cancel");
    // The quit was taken back, so the next one is the first again.
    window.press("cmd-q");
    assert!(!window.cx.has_pending_prompt());
    assert_eq!(window.quits(), 0);
    answer(&mut window, "Quit now");
    assert_eq!(window.quits(), 1);
}

#[gpui_kit::test]
fn what_is_typed_during_a_save_is_still_unsaved(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.click_middle(TICK);
    window.start_saving();
    let position = window.cx.debug_bounds(ANSWER).unwrap().center();
    // Without letting the save run on, as `simulate_click` does.
    window.cx.update(|window, cx| {
        let down = MouseDownEvent {
            position,
            click_count: 1,
            ..Default::default()
        };
        let up = MouseUpEvent {
            position,
            click_count: 1,
            ..Default::default()
        };
        window.dispatch_event(down.to_platform_input(), cx);
        window.dispatch_event(up.to_platform_input(), cx);
    });
    window.quit_at_once();
    window.wait_for("the copy", |window| window.files().len() == 4);
    window.wait_for("the question", |window| window.cx.has_pending_prompt());
    assert_eq!(window.quits(), 0);
    window.answer("Save a copy");
    window.wait_for("the quit", |window| window.quits() == 1);
    assert_eq!(window.files().len(), 5);
}

#[gpui_kit::test]
fn a_form_the_user_renames_stays_and_its_copy_gets_the_new_name(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.type_name("Jordan");
    window.rename("a.pdf", "z.pdf");
    window.check_file("z.pdf");
    assert!(!window.cx.has_pending_prompt());
    assert!(window.is_unsaved());
    assert_eq!(window.boxes()[0], "Jordan");

    window.save();
    assert_eq!(window.saved_name("z (filled).pdf"), "Jordan");
    let files = ["b.pdf", "visa", "z (filled).pdf", "z.pdf"];
    assert_eq!(window.files(), files);
    window.index_again();
    window.check_file("z.pdf");
}

/// The user filled in the version in memory, so that is the one to read and search.
#[gpui_kit::test]
fn an_unsaved_form_can_be_read_and_searched_after_its_file_is_gone(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_first_file(cx, WIDE, A4, long_form_pdf(6));
    window.wait_for("the boxes", |window| window.boxes().len() == 6);
    window.type_name("Jordan");
    fs::remove_file(window.path_of("a.pdf")).unwrap();
    window.scroll_down(4000.0);
    assert!(window.on_screen().page > 3);
    window.all_drawn();

    window.press("cmd-f");
    window.paste("tax");
    window.wait_for_count(Some(Count::NoMatches));
    assert_eq!(window.boxes()[0], "Jordan");
}

/// Each run does the save and the rename in another order.
#[gpui_kit::test(iterations = 12)]
fn a_rename_during_a_save_gives_the_copy_the_new_name(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.click_middle(TICK);
    window.start_saving();
    window.rename("a.pdf", "z.pdf");
    window.wait_for("the save", |window| !window.is_acting());
    if window.is_unsaved() {
        // The app was busy with the rename.
        window.save();
    }
    let files = ["b.pdf", "visa", "z (filled).pdf", "z.pdf"];
    assert_eq!(window.files(), files);
}
