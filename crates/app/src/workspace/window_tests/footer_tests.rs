//! The footer in the real window: what stays, what goes, and what the hover shows.

use super::*;
use crate::footer::{Cause, FooterMessage, assert_short};

fn not_copied() -> FooterMessage {
    FooterMessage::problem(Cause::FileAction, "Not copied", "Not copied in full")
}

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
    assert!(window.status().contains("can be added: notes.txt"));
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
        // Away from the footer first, or the last message's hover text would still be open.
        self.cx
            .simulate_mouse_move(point(px(1.0), px(1.0)), None, Modifiers::default());
        self.cx.executor().advance_clock(Duration::from_secs(1));
        self.cx.run_until_parked();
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
    assert!(hover.size.width <= px(600.0), "{hover:?}");
    assert!(hover.size.height > px(60.0), "several lines: {hover:?}");
    assert!(hover.left() >= px(0.0) && hover.right() <= width);
    assert!(
        hover.top() >= px(0.0) && hover.bottom() <= height,
        "{hover:?}"
    );
}

#[gpui_kit::test]
fn a_click_while_the_app_works_is_answered_until_it_is_free(cx: &mut TestAppContext) {
    for message in [files_busy(), copy_busy(), action_busy(), chat_busy()] {
        assert_eq!(message.cause, Cause::Busy);
        assert_short(&message);
    }
    let mut window = TestWindow::open(cx, WIDE);
    window.show(not_copied());
    window.cx.update(|_, cx| {
        window.workspace.update(cx, |workspace, cx| {
            let library = workspace.library.clone();
            library.update(cx, |library, cx| library.start_sync(cx));
            assert!(workspace.index_busy(cx));
            let footer = library.read(cx).footer();
            assert_eq!(footer.text(), files_busy().short);
            assert!(footer.hover().contains("Not copied in full"));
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
    window.show(not_copied());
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

#[gpui_kit::test]
fn a_new_try_that_waits_for_the_app_also_ends_the_old_problem(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    let wrong_file = window.drop_in("notes.txt");
    window.ask_for(wrong_file);
    assert!(window.footer().starts_with("Not copied"));

    let second_try = window.drop_in("notes.pdf");
    let (library, list) = window.cx.update(|_, cx| {
        let workspace = window.workspace.read(cx);
        (workspace.library.clone(), workspace.file_list.clone())
    });
    window.cx.update(|_, cx| {
        library.update(cx, |library, cx| library.start_sync(cx));
        list.update(cx, |_, cx| cx.emit(FileListEvent::Act(second_try)));
    });
    window.wait_for("the second drop", |window| {
        !window.is_acting() && window.path_of("visa/notes.pdf").exists()
    });
    assert_eq!(window.footer(), "Copied to visa");
}

#[gpui_kit::test]
fn a_file_action_ends_only_problems_of_file_actions(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    let no_watch = disk::not_watched(&anyhow::anyhow!("raw"));
    window.show(no_watch.clone());
    let rename = FileAction::Rename {
        file: window.path_of("b.pdf"),
        new_name: "lease.pdf".into(),
    };
    window.ask_for(rename);
    assert_eq!(window.footer(), no_watch.short);
    window.press("cmd-z");
    window.wait_for("the undo", |window| !window.is_acting());
    assert_eq!(window.footer(), no_watch.short);
}

/// The user started nothing, so there is nothing for them to try again.
#[gpui_kit::test]
fn a_busy_index_during_a_check_is_no_problem_and_is_checked_again(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.cx.update(|_, cx| {
        window.workspace.update(cx, |workspace, cx| {
            workspace.follower = Follower::default();
            workspace.follower.check_started();
            let code = rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY);
            let busy = rusqlite::Error::SqliteFailure(code, None);
            let busy = anyhow::Error::new(doc_packer_core::db::DbError::Sqlite(busy));
            workspace.disk_checked(Err(busy.context("cannot compare")), cx);
            assert_eq!(workspace.library.read(cx).footer().text(), "");
            let step = workspace.follower.step(Instant::now(), false);
            assert_eq!(step, crate::follow::Step::Check);
        });
    });
}

#[gpui_kit::test]
fn undo_says_that_the_old_folder_is_gone_and_how_to_skip_it(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    let old = window.path_of("visa");
    window.ask_for(FileAction::Move {
        files: vec![old.join("c.pdf")],
        target: old.parent().unwrap().to_path_buf(),
    });
    fs::remove_dir(&old).unwrap();
    window.press("cmd-z");
    window.wait_for("the undo", |window| !window.is_acting());
    let footer = window.footer();
    assert!(footer.contains("old folder is gone"), "{footer}");
    let status = window.status();
    assert!(status.contains("folder visa is gone"), "{status}");
    assert!(status.contains("to skip it, restart the app"), "{status}");
    assert!(!status.contains("os error"), "{status}");

    // What the message says to do works.
    fs::create_dir(&old).unwrap();
    window.press("cmd-z");
    window.wait_for("the undo", |window| !window.is_acting());
    assert_eq!(window.footer(), "Undone");
    assert!(old.join("c.pdf").exists());
}

#[gpui_kit::test]
fn a_rename_in_a_folder_that_is_gone_names_a_step_that_works(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    let folder = window.path_of("visa");
    fs::remove_dir_all(&folder).unwrap();
    window.ask_for(FileAction::Rename {
        file: folder.join("c.pdf"),
        new_name: "evisa.pdf".into(),
    });
    let footer = window.footer();
    assert!(footer.starts_with("Not renamed"), "{footer}");
    assert!(!footer.contains("choose another folder"), "{footer}");
}

#[gpui_kit::test]
fn the_hover_text_fits_in_the_window_for_many_files(cx: &mut TestAppContext) {
    use crate::user_actions::{hidden_copies_for_test, refused_for_test};
    let mut window = TestWindow::open(cx, WIDE);
    let layout = &tokens().layout;
    let height = px(layout.window_height);
    window
        .cx
        .simulate_resize(size(px(layout.window_width), height));
    window.cx.run_until_parked();
    let mut too_long = Vec::new();
    for message in [refused_for_test(300), hidden_copies_for_test(8)] {
        window.show(message.clone());
        let hover = window.hover_bounds();
        if hover.top() < px(0.0) || hover.bottom() > height {
            too_long.push((message.short, hover.size.height));
        }
    }
    assert!(too_long.is_empty(), "{too_long:?}");

    window.cx.simulate_resize(size(px(500.0), height));
    window.cx.run_until_parked();
    let narrow = window.hover_bounds();
    assert!(
        narrow.left() >= px(0.0) && narrow.right() <= px(500.0),
        "{narrow:?}"
    );
}

/// The buttons must not move away from the mouse when a message comes or a run starts.
#[gpui_kit::test]
fn the_question_stays_where_it_is(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, 640.0);
    window.cx.update(|_, cx| {
        window.workspace.update(cx, |workspace, cx| {
            let files: std::collections::HashSet<String> =
                (0..300).map(|n| format!("hash-{n}")).collect();
            workspace
                .follower
                .add_new_files(files.clone(), Instant::now());
            workspace.follower.take_batch(&files);
            assert_eq!(workspace.follower.question(), Some(300));
            cx.notify();
        });
    });
    window.cx.run_until_parked();
    let buttons = |window: &mut TestWindow| {
        window.cx.update(|window, cx| {
            window.render_frame(cx);
            ["label-new", "label-later"].map(|id| window.try_find(id).map(|found| found.bounds()))
        })
    };
    let quiet = buttons(&mut window);
    for button in quiet {
        let button = button.expect("the question shows");
        assert!(button.left() >= px(0.0) && button.right() <= px(640.0));
    }
    let list_end = window.bounds("footer-text").top();
    window.show(not_copied());
    assert_eq!(buttons(&mut window), quiet, "with a message");
    assert_eq!(window.bounds("footer-text").top(), list_end);
    let library = window
        .cx
        .update(|_, cx| window.workspace.read(cx).library.clone());
    let during = window.cx.update(|window, cx| {
        library.update(cx, |library, cx| {
            library.pretend_job(Some(IndexJob::default()), cx)
        });
        assert!(library.read(cx).shows_progress());
        window.render_frame(cx);
        ["label-new", "label-later"].map(|id| window.try_find(id).map(|found| found.bounds()))
    });
    assert_eq!(during, quiet, "with progress");
}

/// The footer shows the answer, also while the bar over the list shows progress.
#[gpui_kit::test]
fn a_click_during_progress_is_answered_until_it_ends(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    let rename = FileAction::Rename {
        file: window.path_of("b.pdf"),
        new_name: "lease.pdf".into(),
    };
    window.ask_for(rename);
    let library = window
        .cx
        .update(|_, cx| window.workspace.read(cx).library.clone());
    window.cx.update(|_, cx| {
        library.update(cx, |library, cx| {
            library.pretend_job(Some(IndexJob::classifying()), cx)
        });
    });
    window.cx.run_until_parked();
    let is_answered = |window: &mut TestWindow| {
        window
            .cx
            .update(|_, cx| library.read(cx).footer().is_busy())
    };
    assert!(!is_answered(&mut window));
    window.press("cmd-z");
    assert!(is_answered(&mut window));
    window
        .cx
        .update(|_, cx| library.update(cx, |library, cx| library.pretend_job(None, cx)));
    window.cx.run_until_parked();
    assert_eq!(window.footer(), "Renamed");
    assert!(window.path_of("lease.pdf").exists(), "⌘Z did nothing");
}

/// A rename shows no progress, so a second one must not look ignored.
#[gpui_kit::test]
fn a_click_during_another_file_action_is_answered(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    let rename = FileAction::Rename {
        file: window.path_of("b.pdf"),
        new_name: "lease.pdf".into(),
    };
    window.cx.update(|_, cx| {
        window.workspace.update(cx, |workspace, cx| {
            let library = workspace.library.clone();
            library.update(cx, |library, cx| library.run_file_action(rename, cx));
            workspace.undo(cx);
            assert_eq!(library.read(cx).footer().text(), action_busy().short);
        });
    });
    window.wait_for("the rename", |window| !window.is_acting());
    assert_eq!(window.footer(), "Renamed");
}

/// Labelling has its own bar over the list, so the footer still has room for messages.
#[gpui_kit::test]
fn labelling_shows_over_the_list_and_can_be_cancelled(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.show(not_copied());
    let library = window
        .cx
        .update(|_, cx| window.workspace.read(cx).library.clone());
    let labels = |window: &mut TestWindow, done: usize, total: usize| {
        let job = IndexJob::classifying();
        job.done.store(done, std::sync::atomic::Ordering::Relaxed);
        job.total.store(total, std::sync::atomic::Ordering::Relaxed);
        window.cx.update(|window, cx| {
            library.update(cx, |library, cx| library.pretend_job(Some(job), cx));
            window.render_frame(cx);
        });
    };
    // No file needs a label, so the list must not move.
    labels(&mut window, 0, 0);
    assert!(window.cx.debug_bounds("labelling-bar").is_none());

    labels(&mut window, 3, 12);
    let bar = window.bounds("labelling-bar");
    let card = window.bounds("file-card");
    assert!(bar.top() - card.top() <= px(1.0) && bar.right() <= card.right());
    let done = window.bounds("labelling-done");
    assert!((done.size.width * 4.0 - (bar.size.width - px(36.0))).abs() < px(1.0));
    assert!(window.bounds("footer-text").size.width > px(0.0));
    assert_eq!(window.footer(), "Not copied");
    let in_footer = |window: &mut TestWindow| {
        window.cx.update(|window, cx| {
            window.render_frame(cx);
            window.try_find("cancel-index").is_some()
        })
    };
    assert!(!in_footer(&mut window));

    window.click("cancel-labelling");
    let stops = window.cx.update(|window, cx| {
        window.render_frame(cx);
        let stops = library
            .read(cx)
            .job()
            .is_some_and(|job| job.stop_requested());
        stops && window.try_find("cancel-labelling").is_none()
    });
    assert!(stops);
}

/// With the chat and the preview open, a narrow window has no room for the list and its bar.
#[gpui_kit::test]
fn labelling_can_be_cancelled_while_the_list_is_hidden(cx: &mut TestAppContext) {
    let mut window = TestWindow::open_with_chat(cx, SMALL);
    assert_eq!(window.columns().list, None);
    let library = window
        .cx
        .update(|_, cx| window.workspace.read(cx).library.clone());
    window.cx.update(|window, cx| {
        let job = IndexJob::classifying();
        job.total.store(12, std::sync::atomic::Ordering::Relaxed);
        library.update(cx, |library, cx| library.pretend_job(Some(job), cx));
        window.render_frame(cx);
    });
    window.click("cancel-index");
    let stops = window.cx.update(|_, cx| {
        library
            .read(cx)
            .job()
            .is_some_and(|job| job.stop_requested())
    });
    assert!(stops);
}
