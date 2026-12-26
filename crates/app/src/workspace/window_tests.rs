//! The keys and the mouse in the whole window, without a screen. Its folder and data are
//! temporary, and nothing is sent: the first-run notice is never answered.

use std::fs;
use std::time::Duration;

use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{TestAppContext, VisualTestContext, point, px, size};
use tempfile::TempDir;

use super::*;
use crate::indexer::{IndexJob, run_index};
use crate::settings::{Settings, db_path, settings_path};

/// Wide enough for all three columns, and too narrow for them.
const WIDE: f32 = 1340.0;
const SMALL: f32 = 900.0;

struct TestWindow {
    workspace: Entity<Workspace>,
    cx: VisualTestContext,
    _dirs: [TempDir; 2],
}

impl TestWindow {
    /// The list holds the folder, `a.pdf`, `b.pdf`, the folder `visa` and `visa/c.pdf`; the
    /// preview is open on `a.pdf`.
    fn open(cx: &mut TestAppContext, width: f32) -> TestWindow {
        let (docs, data) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let root = docs.path().canonicalize().unwrap();
        fs::create_dir(root.join("visa")).unwrap();
        for name in ["a.pdf", "b.pdf", "visa/c.pdf"] {
            fs::write(root.join(name), name).unwrap();
        }
        let app_dir = data.path().to_path_buf();
        let folders = vec![root];
        run_index(&db_path(&app_dir), &folders, &IndexJob::default(), None).unwrap();
        let settings = Settings {
            folders,
            ..Settings::default()
        };
        settings.save(&settings_path(&app_dir)).unwrap();

        // The preview's drawing threads and the folder watcher are real threads.
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
            crate::keymap::bind_keys(cx);
        });
        let mut workspace = None;
        let handle = cx.open_window(size(px(width), px(800.0)), |window, cx| {
            let library = cx.new(|cx| Library::new(Ok(app_dir), cx));
            let view = cx.new(|cx| Workspace::new(Instant::now(), library, window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        let mut window = TestWindow {
            workspace: workspace.unwrap(),
            cx: VisualTestContext::from_window(handle.into(), cx),
            _dirs: [docs, data],
        };
        window.resize(width);
        window.press("space");
        for _ in 0..5 {
            if window.preview_file().as_deref() == Some("a.pdf") {
                return window;
            }
            window.press("down");
        }
        panic!("a.pdf is not in the list");
    }

    fn resize(&mut self, width: f32) {
        self.cx.simulate_resize(size(px(width), px(800.0)));
        self.cx.run_until_parked();
    }

    fn press(&mut self, key: &str) {
        self.cx.update(|window, cx| window.press(key, cx));
        self.cx.run_until_parked();
    }

    fn click(&mut self, id: &'static str) {
        self.cx.update(|window, cx| window.click(id, cx));
        self.cx.run_until_parked();
    }

    /// Presses Tab until the preview's button `id` has the keyboard.
    fn tab_to(&mut self, id: &'static str) {
        for _ in 0..20 {
            self.press("tab");
            if self.has_keyboard(id) {
                return;
            }
        }
        panic!("Tab never reached {id}");
    }

    fn has_keyboard(&mut self, id: &'static str) -> bool {
        self.cx.update(|window, cx| {
            window.render_frame(cx);
            window.try_find(id).and_then(|found| found.focused()) == Some(true)
        })
    }

    fn list_has_keyboard(&mut self) -> bool {
        self.cx.update(|window, cx| {
            let list = self.workspace.read(cx).file_list.read(cx);
            list.focus_handle().is_focused(window)
        })
    }

    fn is_open(&mut self) -> bool {
        self.cx
            .update(|_, cx| self.workspace.read(cx).preview.read(cx).is_open())
    }

    fn is_expanded(&mut self) -> bool {
        self.cx
            .update(|_, cx| self.workspace.read(cx).preview.read(cx).is_expanded())
    }

    fn settings_open(&mut self) -> bool {
        self.cx
            .update(|_, cx| self.workspace.read(cx).settings_open)
    }

    fn drawn_px(&mut self) -> u32 {
        self.cx
            .update(|_, cx| self.workspace.read(cx).preview.read(cx).drawn_px())
    }

    fn columns(&mut self) -> Columns {
        let workspace = self.workspace.clone();
        self.cx.update(|window, cx| {
            workspace.update(cx, |workspace, cx| workspace.columns(window, cx))
        })
    }

    fn preview_file(&mut self) -> Option<String> {
        self.cx.update(|_, cx| {
            let path = self.workspace.read(cx).preview.read(cx).path()?;
            Some(path.file_name()?.to_string_lossy().into_owned())
        })
    }
}

#[gpui_kit::test]
fn esc_goes_back_from_expanded_then_closes_the_column_then_settings(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.press("cmd-,");
    window.click("expand-preview");
    assert!(window.is_expanded());

    window.press("escape");
    assert!(!window.is_expanded() && window.is_open() && window.settings_open());
    window.press("escape");
    assert!(!window.is_open() && window.settings_open());
    window.press("escape");
    assert!(!window.settings_open());
}

#[gpui_kit::test]
fn the_arrows_go_from_file_to_file_while_the_list_is_hidden(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.click("expand-preview");
    let mut seen = Vec::new();
    for key in ["down", "down", "up", "up"] {
        window.press(key);
        seen.extend(window.preview_file());
    }
    assert_eq!(seen.len(), 4, "a folder was selected: {seen:?}");
    assert_eq!(seen[3], "a.pdf");
    assert!(seen.contains(&"b.pdf".to_string()), "{seen:?}");
}

#[gpui_kit::test]
fn space_and_the_arrows_work_in_a_small_window(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, SMALL);
    assert_eq!(window.columns().list, None);
    window.press("down");
    assert_ne!(window.preview_file().as_deref(), Some("a.pdf"));

    window.press("space");
    assert!(!window.is_open());
    assert!(window.columns().list.is_some());
    window.press("space");
    window.press("escape");
    assert!(!window.is_open());
}

#[gpui_kit::test]
fn keys_that_need_the_chat_or_the_footer_leave_expanded_first(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    for key in ["cmd-k", "cmd-n", "cmd-z", "cmd-enter", "cmd-,", "cmd-o"] {
        window.click("expand-preview");
        assert!(window.is_expanded(), "before {key}");
        window.press(key);
        assert!(!window.is_expanded() && window.is_open(), "{key}");
    }
    assert!(window.settings_open());
}

#[gpui_kit::test]
fn the_first_run_notice_is_never_hidden(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.press("cmd-,");
    window.click("expand-preview");
    let panel = window
        .cx
        .update(|_, cx| window.workspace.read(cx).panel.clone());
    window.cx.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.consent().ask();
            // As the panel does ten times a second during a run.
            cx.notify();
        })
    });
    window.cx.run_until_parked();
    assert!(!window.is_expanded() && !window.settings_open());
}

#[gpui_kit::test]
fn space_presses_the_button_that_has_the_keyboard(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.click("expand-preview");
    window.tab_to("expand-preview");
    window.press("space");
    assert!(!window.is_expanded() && window.is_open());
    assert!(window.list_has_keyboard());

    window.click("expand-preview");
    window.tab_to("close-preview");
    window.press("space");
    assert!(!window.is_open());
    assert!(window.list_has_keyboard());
}

#[gpui_kit::test]
fn closing_with_the_mouse_gives_the_list_the_keyboard_back(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.click("expand-preview");
    window.tab_to("expand-preview");
    window.click("close-preview");
    assert!(!window.is_open() && window.list_has_keyboard());

    // Unless the user was typing in the chat.
    window.press("space");
    window.press("cmd-k");
    window.click("close-preview");
    assert!(!window.is_open() && !window.list_has_keyboard());
}

#[gpui_kit::test]
fn esc_on_a_button_gives_the_list_the_keyboard(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.click("expand-preview");
    window.tab_to("close-preview");
    window.press("escape");
    assert!(window.is_open() && window.list_has_keyboard());
    window.press("escape");
    assert!(!window.is_open());

    let mut small = window;
    small.press("space");
    small.resize(SMALL);
    small.tab_to("close-preview");
    small.press("escape");
    assert!(!small.is_open() && small.list_has_keyboard());
}

#[gpui_kit::test]
fn dragging_the_edge_draws_the_page_again_only_when_it_rests(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    let before = window.drawn_px();
    let edge = WIDE - 350.0 - 12.0 - 360.0;
    let at = |x: f32| point(px(x), px(400.0));
    window
        .cx
        .update(|window, cx| window.drag(at(edge), at(edge - 80.0), cx));

    assert_eq!(window.columns().preview, Some(440.0));
    assert_eq!(window.drawn_px(), before);
    window
        .cx
        .executor()
        .advance_clock(Duration::from_millis(200));
    window.cx.run_until_parked();
    assert!(window.drawn_px() > before);
}
