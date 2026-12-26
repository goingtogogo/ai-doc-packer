//! Filling in a form in the preview and saving a copy, with the real keys, mouse and PDFKit.

use doc_packer_core::preview::{BoxKind, PreviewFile};

use super::*;
use crate::preview::print::fake_panel;
use crate::preview::test_pdf::form_pdf;

const NAME: &str = "box-0-0";
const TICK: &str = "box-0-1";
const CHOICE: &str = "box-0-2";
const SHORT: &str = "box-0-3";
const LONG: &str = "box-0-4";
const ANSWER: &str = "box-0-5";

const QUESTION: &str = "Save a copy of this form?";

impl TestWindow {
    /// `a.pdf` is a form, and its boxes are known.
    fn with_form(cx: &mut TestAppContext, width: f32) -> TestWindow {
        let mut window = TestWindow::with_first_file(cx, width, A4, form_pdf());
        window.wait_for("the boxes", |window| window.boxes().len() == 6);
        window
    }

    fn wait_for(&mut self, what: &str, ready: impl Fn(&mut TestWindow) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !ready(self) {
            assert!(Instant::now() < deadline, "waited for {what}");
            std::thread::sleep(Duration::from_millis(2));
            self.cx.run_until_parked();
            self.cx.update(|window, cx| window.render_frame(cx));
        }
    }

    fn boxes(&mut self) -> Vec<String> {
        self.cx
            .update(|_, cx| self.workspace.read(cx).preview.read(cx).boxes_on(0))
    }

    fn is_unsaved(&mut self) -> bool {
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

    fn status(&mut self) -> String {
        self.cx.update(|_, cx| {
            let library = self.workspace.read(cx).library.read(cx);
            library.status().to_string()
        })
    }

    fn is_acting(&mut self) -> bool {
        self.cx
            .update(|_, cx| self.workspace.read(cx).library.read(cx).is_acting())
    }

    fn answer(&mut self, answer: &str) {
        let (question, _) = self.cx.pending_prompt().expect("a question");
        assert_eq!(question, QUESTION);
        self.cx.simulate_prompt_answer(answer);
        self.cx.run_until_parked();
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
    let words = boxes.iter().map(|b| crate::preview::in_words((b, None)));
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
    let quits = |window: &mut TestWindow| window.cx.update(|_, cx| cx.global::<Quits>().0);
    // As the Dock and logging out do it.
    let dock_quit = |window: &mut TestWindow| {
        window.cx.cx.update(|cx| cx.dispatch_action(&Quit));
        window.cx.run_until_parked();
    };
    window.press("cmd-q");
    assert_eq!(quits(&mut window), 1);
    dock_quit(&mut window);
    assert_eq!(quits(&mut window), 2);
    assert!(!window.cx.has_pending_prompt());

    window.click_middle(TICK);
    window.press("cmd-q");
    window.answer("Cancel");
    dock_quit(&mut window);
    window.answer("Cancel");
    assert_eq!(quits(&mut window), 2);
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
fn undo_in_a_box_never_reaches_the_files(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.click_middle(TICK);
    window.save();
    window.type_name("ab");
    for _ in 0..5 {
        window.press("cmd-z");
    }
    window.rest();
    assert_eq!(window.boxes()[0], "");
    assert_eq!(window.files().len(), 4, "the copy is still there");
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
    assert!(window.status().contains("then save again"));
    window.wait_for("the other action", |window| !window.is_acting());
    assert_eq!(window.files(), ONLY_THE_FILES);
    assert!(window.is_unsaved());

    window.press("space");
    window.answer("Save a copy");
    window.wait_for("the column to close", |window| !window.is_open());
    assert_eq!(window.files().len(), 4);
}

#[gpui_kit::test]
fn undo_removes_the_copy_and_the_values_are_unsaved_again(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.type_name("Jordan");
    window.press("escape");
    window.save();
    window.press("cmd-z");
    window.wait_for("the undo", |window| window.is_unsaved());
    assert_eq!(window.files(), ONLY_THE_FILES);
    assert_eq!(window.boxes()[0], "Jordan");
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
