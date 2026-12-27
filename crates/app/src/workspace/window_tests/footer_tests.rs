//! The footer in the real window: what stays, what goes, and what the hover shows.

use super::*;
use crate::footer::FooterMessage;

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

/// The way to a kept file is only on hover, so none of it may be outside the window.
#[gpui_kit::test]
fn a_long_hover_text_wraps_inside_the_window(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, SMALL);
    let long = "The whole copy is in the hidden file, and this is how to keep it. ".repeat(12);
    window.show(FooterMessage::problem("Kept", long));
    let at = window.bounds("footer-text").center();
    window
        .cx
        .simulate_mouse_move(at, None, Modifiers::default());
    window
        .cx
        .executor()
        .advance_clock(Duration::from_millis(1000));
    window.cx.run_until_parked();
    let hover = window.bounds("footer-hover");
    assert!(hover.size.width <= px(480.0), "{hover:?}");
    assert!(hover.size.height > px(60.0), "several lines: {hover:?}");
    assert!(hover.left() >= px(0.0) && hover.right() <= px(SMALL));
    assert!(hover.top() >= px(0.0) && hover.bottom() <= px(800.0));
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
