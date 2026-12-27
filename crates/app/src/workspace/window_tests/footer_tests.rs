//! The footer in the real window: what stays, what goes, and what the hover shows.

use super::*;
use crate::footer::{FooterMessage, Kind, assert_short};

impl TestWindow {
    fn footer(&mut self) -> String {
        self.cx.update(|_, cx| {
            let library = self.workspace.read(cx).library.read(cx);
            library.footer().text().to_string()
        })
    }

    fn show(&mut self, message: FooterMessage) {
        self.cx.update(|_, cx| {
            let library = self.workspace.read(cx).library.clone();
            library.update(cx, |library, cx| library.show(message, cx));
        });
        self.cx.run_until_parked();
    }

    /// As if the user dropped or renamed it in the list.
    fn ask_for(&mut self, action: FileAction) {
        let list = self
            .cx
            .update(|_, cx| self.workspace.read(cx).file_list.clone());
        self.cx.update(|_, cx| {
            list.update(cx, |_, cx| cx.emit(FileListEvent::Act(action)));
        });
        self.cx.run_until_parked();
        self.wait_for("the action", |window| !window.is_acting());
    }

    fn drop_in(&self, name: &str) -> FileAction {
        let file = self._dirs[1].path().join(name);
        fs::write(&file, name).unwrap();
        FileAction::CopyDropped {
            files: vec![file],
            target: self.path_of("visa"),
        }
    }
}

#[gpui_kit::test]
fn a_problem_stays_when_the_next_drop_works_and_goes_with_the_next_try(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    let (bad, good) = (window.drop_in("notes.txt"), window.drop_in("letter.pdf"));
    // Both wait, and run one after the other.
    window.cx.update(|_, cx| {
        window.workspace.update(cx, |workspace, cx| {
            workspace.waiting_drops.add(bad);
            workspace.waiting_drops.add(good);
            workspace.run_next_drop(cx);
        });
    });
    window.wait_for("both drops", |window| {
        !window.is_acting() && window.path_of("visa/letter.pdf").exists()
    });
    assert_eq!(
        window.footer(),
        "Not copied: only PDFs and photos can be added"
    );
    assert!(window.status().contains("notes.txt: not copied"));
    assert!(window.status().contains("Copied letter.pdf to visa"));

    let second_try = window.drop_in("notes.pdf");
    window.ask_for(second_try);
    assert_eq!(window.footer(), "Copied to visa");
    assert!(!window.status().contains("notes.txt"));
}

#[gpui_kit::test]
fn a_success_shows_no_file_name(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    let rename = FileAction::Rename {
        file: window.path_of("b.pdf"),
        new_name: "lease.pdf".into(),
    };
    window.ask_for(rename);
    assert_eq!(window.footer(), "Renamed");
    window.press("cmd-z");
    window.wait_for("the undo", |window| !window.is_acting());
    assert_eq!(window.footer(), "Undone");
}

impl TestWindow {
    /// Where the hover text is, with the mouse on the footer.
    fn hover_bounds(&mut self) -> Bounds<Pixels> {
        let at = self.bounds("footer-text").center();
        self.cx.simulate_mouse_move(at, None, Modifiers::default());
        self.cx.executor().advance_clock(Duration::from_secs(1));
        self.cx.run_until_parked();
        self.bounds("footer-hover")
    }
}

/// The way to a kept file is only on hover, so none of it may be outside the window.
#[gpui_kit::test]
fn a_hover_text_about_many_kept_files_is_all_in_the_window(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    let layout = &tokens().layout;
    let (width, height) = (px(layout.window_width), px(layout.window_height));
    window.cx.simulate_resize(size(width, height));
    window.cx.run_until_parked();
    window.show(crate::user_actions::kept_by_undo_for_test(30));
    let hover = window.hover_bounds();
    assert!(hover.size.width <= px(480.0), "{hover:?}");
    assert!(hover.size.height > px(60.0), "several lines: {hover:?}");
    assert!(hover.left() >= px(0.0) && hover.right() <= width);
    assert!(
        hover.top() >= px(0.0) && hover.bottom() <= height,
        "{hover:?}"
    );
}

#[gpui_kit::test]
fn a_click_while_the_app_works_is_answered_until_it_is_free(cx: &mut TestAppContext) {
    for message in [files_busy(), action_busy(), chat_busy()] {
        assert_eq!(message.kind, Kind::Wait);
        assert_short(&message);
    }
    let mut window = TestWindow::open(cx, WIDE);
    window.show(FooterMessage::problem("Not copied", "a.pdf: not copied"));
    window.cx.update(|_, cx| {
        window.workspace.update(cx, |workspace, cx| {
            let library = workspace.library.clone();
            library.update(cx, |library, cx| library.start_sync(cx));
            assert!(workspace.index_busy(cx));
            let footer = library.read(cx).footer();
            assert_eq!(footer.text(), files_busy().short);
            assert!(footer.hover().contains("a.pdf: not copied"));
        });
    });
    window.wait_for("the reading", |window| {
        let workspace = window.workspace.clone();
        window
            .cx
            .update(|_, cx| !workspace.read(cx).library.read(cx).is_busy())
    });
    assert_eq!(window.footer(), "Not copied");
}

#[gpui_kit::test]
fn waiting_files_never_take_the_room_of_a_message(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.show(FooterMessage::problem("Not copied", "Not copied"));
    let alone = window.bounds("footer-text");
    let waiting = window.drop_in("letter.pdf");
    window.cx.update(|_, cx| {
        window.workspace.update(cx, |workspace, cx| {
            workspace.waiting_drops.add(waiting);
            cx.notify();
        });
    });
    let beside = window.bounds("footer-text");
    assert_eq!(beside.size.width, alone.size.width);
    assert!(window.bounds("footer-others").top() >= beside.bottom());
}
