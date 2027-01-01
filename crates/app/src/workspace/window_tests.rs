//! The keys and the mouse in the whole window, without a screen. Its folder and data are
//! temporary, and nothing is sent: the first-run notice is never answered.

use std::fs;
use std::time::Duration;

use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    Bounds, InputEvent as _, Modifiers, MouseDownEvent, MouseUpEvent, PinchEvent, Pixels, Point,
    TestAppContext, TouchPhase, VisualTestContext, point, px, size,
};
use tempfile::TempDir;

use super::*;
use crate::indexer::{IndexJob, run_index};
use crate::keymap::Quit;
use crate::preview::OnScreen;
use crate::preview::test_pdf::{A4, blank_pdf};
use crate::settings::{ModelSetting, Settings, db_path, settings_path};

mod chat_button_tests;
mod chat_tests;
mod finder_tests;
mod footer_tests;
mod form_tests;
mod model_tests;
mod onboarding_tests;
mod print_tests;
mod text;

/// Wide enough for all three columns, and too narrow for them: with the chat open, the preview
/// takes the list's place.
const WIDE: f32 = 1340.0;
const SMALL: f32 = 900.0;

/// How many times the app would have quit.
struct Quits(usize);

impl gpui_kit::Global for Quits {}

struct TestWindow {
    workspace: Entity<Workspace>,
    cx: VisualTestContext,
    _dirs: [TempDir; 2],
}

impl TestWindow {
    /// The list holds the folder, `a.pdf`, `b.pdf`, the folder `visa` and `visa/c.pdf`; the
    /// preview is open on `a.pdf`.
    fn open(cx: &mut TestAppContext, width: f32) -> TestWindow {
        TestWindow::with_pages(cx, width, A4)
    }

    /// The same, with every page this size.
    fn with_pages(cx: &mut TestAppContext, width: f32, page: (u32, u32)) -> TestWindow {
        TestWindow::with_first_file(cx, width, page, blank_pdf(12, page))
    }

    /// The same, with this as `a.pdf`.
    fn with_first_file(
        cx: &mut TestAppContext,
        width: f32,
        page: (u32, u32),
        first: String,
    ) -> TestWindow {
        TestWindow::with_more_folders(cx, width, page, first, &[])
    }

    /// The same, with these folders added after the first one.
    fn with_more_folders(
        cx: &mut TestAppContext,
        width: f32,
        page: (u32, u32),
        first: String,
        more: &[PathBuf],
    ) -> TestWindow {
        let (docs, data) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let root = docs.path().canonicalize().unwrap();
        fs::create_dir(root.join("visa")).unwrap();
        fs::write(root.join("a.pdf"), first).unwrap();
        for (name, pages) in [("b.pdf", 2), ("visa/c.pdf", 3)] {
            fs::write(root.join(name), blank_pdf(pages, page)).unwrap();
        }
        let app_dir = data.path().to_path_buf();
        let mut folders = vec![root];
        folders.extend_from_slice(more);
        run_index(&db_path(&app_dir), &folders, &IndexJob::default(), None).unwrap();
        let settings = Settings {
            folders,
            model: ModelSetting::Chosen(ModelChoice::Hosted),
            ..Settings::default()
        };
        settings.save(&settings_path(&app_dir)).unwrap();

        let mut window = TestWindow::start(cx, width, [docs, data]);
        window.press("space");
        for _ in 0..5 {
            if window.preview_file().as_deref() == Some("a.pdf") {
                return window;
            }
            window.press("down");
        }
        panic!("a.pdf is not in the list");
    }

    /// The app as it starts with these folders: the documents, then the app's own data.
    fn start(cx: &mut TestAppContext, width: f32, dirs: [TempDir; 2]) -> TestWindow {
        let app_dir = dirs[1].path().to_path_buf();
        // The preview's drawing threads and the folder watcher are real threads.
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
            crate::keymap::bind_keys(cx);
            // As in `main`, but only counted.
            cx.set_global(Quits(0));
            cx.on_action(|_: &Quit, cx| cx.global_mut::<Quits>().0 += 1);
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
            _dirs: dirs,
        };
        window.resize(width);
        window
    }

    /// The same as `open`, with the chat open and the keyboard still in the list.
    fn open_with_chat(cx: &mut TestAppContext, width: f32) -> TestWindow {
        let mut window = TestWindow::open(cx, width);
        window.open_chat();
        window
    }

    fn open_chat(&mut self) {
        let workspace = self.workspace.clone();
        self.cx.update(|window, cx| {
            workspace.update(cx, |workspace, cx| workspace.open_chat(window, cx))
        });
        self.cx.run_until_parked();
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

    /// What the preview shows once its file is open, which happens on a real thread.
    fn on_screen(&mut self) -> OnScreen {
        self.wait_until(|shown| shown.pages > 0)
    }

    /// The same, once every picture is drawn.
    fn all_drawn(&mut self) -> OnScreen {
        self.wait_until(|shown| shown.pages > 0 && shown.missing == 0)
    }

    fn wait_until(&mut self, ready: impl Fn(&OnScreen) -> bool) -> OnScreen {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            self.cx.run_until_parked();
            let shown = self.cx.update(|window, cx| {
                window.render_frame(cx);
                self.workspace.read(cx).preview.read(cx).on_screen()
            });
            assert!(shown.bytes <= 128 * 1024 * 1024, "{shown:?}");
            if ready(&shown) {
                return shown;
            }
            assert!(Instant::now() < deadline, "still waiting: {shown:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Lets the time pass after which the preview draws sharp pictures and the files beside.
    fn rest(&mut self) {
        self.cx.run_until_parked();
        let executor = self.cx.executor();
        executor.advance_clock(Duration::from_millis(200));
        self.cx.run_until_parked();
    }

    /// One step of a pinch: 0.1 zooms in by 10%.
    fn pinch(&mut self, delta: f32) {
        let position = self.page_middle();
        self.cx
            .simulate_mouse_move(position, None, Modifiers::default());
        self.cx.simulate_event(PinchEvent {
            position,
            delta,
            modifiers: Modifiers::default(),
            phase: TouchPhase::Moved,
        });
        self.cx.run_until_parked();
    }

    /// Where a part of the preview was drawn last, by its `debug_selector`.
    fn bounds(&mut self, name: &'static str) -> Bounds<Pixels> {
        self.cx.update(|window, cx| window.render_frame(cx));
        self.cx.debug_bounds(name).expect(name)
    }

    fn click_middle(&mut self, name: &'static str) {
        let at = self.bounds(name).center();
        self.cx.simulate_click(at, Modifiers::default());
        self.cx.run_until_parked();
    }

    fn path_of(&self, name: &str) -> PathBuf {
        self._dirs[0].path().canonicalize().unwrap().join(name)
    }

    /// Presses ↓ or ↑ until the preview is on this file.
    fn go_to(&mut self, name: &str, key: &str) {
        for _ in 0..5 {
            if self.preview_file().as_deref() == Some(name) {
                return;
            }
            self.press(key);
        }
        panic!("{name} is not in the list");
    }

    fn preview_has_keyboard(&mut self) -> bool {
        self.cx.update(|window, cx| {
            let preview = self.workspace.read(cx).preview.read(cx);
            preview.has_keyboard(window, cx)
        })
    }

    fn page_middle(&mut self) -> Point<Pixels> {
        let columns = self.columns();
        let beside = columns.chat.map_or(12.0, |chat| chat + 12.0);
        let preview = columns.preview.unwrap();
        point(px(WIDE - beside - preview / 2.0), px(400.0))
    }

    fn click_page(&mut self) {
        let at = self.page_middle();
        self.cx.simulate_click(at, Modifiers::default());
        self.cx.run_until_parked();
    }

    fn columns(&mut self) -> Columns {
        let workspace = self.workspace.clone();
        self.cx.update(|window, cx| {
            workspace.update(cx, |workspace, cx| workspace.columns(window, cx))
        })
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

    fn is_acting(&mut self) -> bool {
        self.cx
            .update(|_, cx| self.workspace.read(cx).library.read(cx).is_acting())
    }

    /// All the footer has to tell, as on hover.
    fn status(&mut self) -> String {
        self.cx.update(|_, cx| {
            let library = self.workspace.read(cx).library.read(cx);
            library.footer().hover()
        })
    }

    /// The user's own rename in the list.
    fn rename(&mut self, name: &str, new_name: &str) {
        self.act(FileAction::Rename {
            file: self.path_of(name),
            new_name: new_name.into(),
        });
    }

    fn act(&mut self, action: FileAction) {
        self.cx.update(|_, cx| {
            let library = self.workspace.read(cx).library.clone();
            library.update(cx, |library, cx| library.run_file_action(action, cx));
        });
        self.wait_for("the action", |window| !window.is_acting());
        self.cx.run_until_parked();
    }

    fn paste(&mut self, text: &str) {
        let item = gpui_kit::ClipboardItem::new_string(text.to_string());
        self.cx.update(|_, cx| cx.write_to_clipboard(item));
        self.press("cmd-v");
    }

    fn picked_path(&mut self) -> Option<PathBuf> {
        self.cx
            .update(|_, cx| self.workspace.read(cx).file_list.read(cx).picked_path())
    }

    /// The list and the preview are both on this file.
    fn check_file(&mut self, name: &str) {
        let path = Some(self.path_of(name));
        assert_eq!(self.picked_path(), path, "the list");
        let shown = self.cx.update(|_, cx| {
            let preview = self.workspace.read(cx).preview.read(cx);
            preview.path().map(PathBuf::from)
        });
        assert_eq!(shown, path, "the preview");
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
    let mut window = TestWindow::open_with_chat(cx, SMALL);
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
    small.open_chat();
    small.resize(SMALL);
    small.tab_to("close-preview");
    small.press("escape");
    assert!(!small.is_open() && small.list_has_keyboard());
}

#[gpui_kit::test]
fn dragging_the_edge_draws_the_page_again_only_when_it_rests(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    let before = window.on_screen().drawn_px;
    let edge = WIDE - 12.0 - 360.0;
    let at = |x: f32| point(px(x), px(400.0));
    window
        .cx
        .update(|window, cx| window.drag(at(edge), at(edge - 80.0), cx));

    assert_eq!(window.columns().preview, Some(440.0));
    assert_eq!(window.on_screen().drawn_px, before);
    window
        .cx
        .executor()
        .advance_clock(Duration::from_millis(200));
    window.cx.run_until_parked();
    assert!(window.on_screen().drawn_px > before);
}

/// Presses each key and checks the page, the zoom and the turns after it.
fn check_page_keys(window: &mut TestWindow) {
    window.on_screen();
    for (key, page, percent, turns) in [
        ("end", 12, 100.0, 0),
        ("home", 1, 100.0, 0),
        ("cmd-=", 1, 125.0, 0),
        ("cmd-+", 1, 150.0, 0),
        ("cmd--", 1, 125.0, 0),
        ("cmd-0", 1, 100.0, 0),
        ("cmd-l", 1, 100.0, 3),
        ("cmd-r", 1, 100.0, 0),
        ("cmd-r", 1, 100.0, 1),
        ("cmd-l", 1, 100.0, 0),
    ] {
        window.press(key);
        let shown = window.on_screen();
        assert_eq!((shown.percent, shown.turns), (percent, turns), "{key}");
        // Pages on their side are short, so the next one may be in the middle of the view.
        if turns == 0 {
            assert_eq!(shown.page, page, "{key}");
        }
    }
    window.press("pagedown");
    window.press("pagedown");
    assert!(window.on_screen().page > 1);
    window.press("pageup");
    window.press("pageup");
    assert_eq!(window.on_screen().page, 1);
}

#[gpui_kit::test]
fn the_page_keys_work_from_the_list_the_page_and_a_button(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    assert_eq!(window.on_screen().pages, 12);
    assert!(window.list_has_keyboard());
    check_page_keys(&mut window);

    window.click_page();
    assert!(window.preview_has_keyboard() && !window.list_has_keyboard());
    check_page_keys(&mut window);

    window.tab_to("zoom-in");
    check_page_keys(&mut window);
}

#[gpui_kit::test]
fn the_page_keys_work_while_the_list_is_hidden(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.click("expand-preview");
    check_page_keys(&mut window);

    let mut small = window;
    small.press("escape");
    small.open_chat();
    small.resize(SMALL);
    assert_eq!(small.columns().list, None);
    check_page_keys(&mut small);
}

#[gpui_kit::test]
fn zoom_and_turning_work_while_the_user_types_in_the_chat(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.on_screen();
    window.press("cmd-k");
    window.press("cmd-=");
    window.press("cmd-r");
    // These two belong to the text box.
    window.press("end");
    window.press("pagedown");
    let shown = window.on_screen();
    assert_eq!((shown.page, shown.percent, shown.turns), (1, 125.0, 1));
}

#[gpui_kit::test]
fn space_presses_the_buttons_under_the_page(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.on_screen();
    window.tab_to("zoom-in");
    window.press("space");
    assert_eq!(window.on_screen().percent, 125.0);
    window.tab_to("zoom-reset");
    window.press("space");
    assert_eq!(window.on_screen().percent, 100.0);
    window.tab_to("zoom-out");
    window.press("space");
    assert_eq!(window.on_screen().percent, 75.0);
    window.tab_to("thumbnails");
    window.press("space");
    assert!(window.on_screen().thumbs && window.is_open());
    window.press("space");
    assert!(!window.on_screen().thumbs && window.is_open());
}

#[gpui_kit::test]
fn thumbnails_stay_for_the_next_file_which_starts_afresh(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.on_screen();
    window.click("thumbnails");
    window.press("end");
    window.press("cmd-=");
    window.press("cmd-r");

    window.click_page();
    window.press("down");
    assert_ne!(window.preview_file().as_deref(), Some("a.pdf"));
    let shown = window.on_screen();
    assert!(shown.thumbs && shown.pages < 12);
    assert_eq!((shown.page, shown.percent, shown.turns), (1, 100.0, 0));
}

#[gpui_kit::test]
fn esc_and_space_on_the_page_close_the_column(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    for key in ["escape", "space"] {
        window.on_screen();
        window.click_page();
        assert!(window.preview_has_keyboard());
        window.press(key);
        assert!(!window.is_open() && window.list_has_keyboard(), "{key}");
        window.press("space");
    }

    // The × clicked while a button under the page has the keyboard.
    window.on_screen();
    window.tab_to("zoom-in");
    window.click("close-preview");
    assert!(!window.is_open() && window.list_has_keyboard());
}

#[gpui_kit::test]
fn expanding_keeps_the_page_and_stops_it_at_its_widest(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.on_screen();
    for _ in 0..4 {
        window.press("pagedown");
    }
    let page = window.on_screen().page;
    assert!(page > 1);
    window.click("expand-preview");
    window.on_screen();
    window
        .cx
        .executor()
        .advance_clock(Duration::from_millis(200));
    let scale = window.cx.update(|window, _| window.scale_factor());
    assert_eq!(window.on_screen().drawn_px, (900.0 * scale) as u32);
    window.press("escape");
    assert_eq!(window.on_screen().page, page);
}

#[gpui_kit::test]
fn when_the_focused_button_goes_away_the_list_gets_the_keyboard(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    fs::write(window.path_of("b.pdf"), "not a document").unwrap();
    for expanded in [false, true] {
        window.on_screen();
        if expanded {
            window.click("expand-preview");
        }
        window.tab_to("zoom-in");
        window.go_to("b.pdf", "down");
        window.wait_until(|shown| shown.failed);
        assert!(window.list_has_keyboard());

        // The keys go on working.
        window.go_to("a.pdf", "up");
        window.on_screen();
        window.press("escape");
        assert_eq!(window.is_open(), expanded);
        if !expanded {
            window.press("space");
        }
    }
    assert!(window.columns().list.is_some());
}

/// `wait_until` checks the memory after every picture.
#[gpui_kit::test]
fn pinching_out_from_the_largest_size_stays_within_the_memory_limit(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    for expanded in [false, true] {
        if expanded {
            window.click("expand-preview");
        }
        window.on_screen();
        for _ in 0..14 {
            window.press("cmd-=");
        }
        window.rest();
        assert_eq!(window.all_drawn().percent, 400.0);
        window.pinch(-0.9);
        assert_eq!(window.all_drawn().percent, 50.0);
        window.rest();
        window.all_drawn();
    }
}

#[gpui_kit::test]
fn large_square_pages_stay_within_the_memory_limit_at_rest(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_pages(cx, WIDE, (600, 600));
    window.click("expand-preview");
    window.on_screen();
    for _ in 0..12 {
        window.press("cmd-=");
        window.press("pagedown");
        window.rest();
        window.all_drawn();
    }
}

#[gpui_kit::test]
fn a_pinch_only_stretches_until_the_fingers_rest(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    let before = window.all_drawn();
    for _ in 0..5 {
        window.pinch(0.1);
        let shown = window.on_screen();
        assert!(shown.percent > before.percent);
        assert_eq!(shown.drawn_px, before.drawn_px);
    }
    window.rest();
    assert!(window.on_screen().drawn_px > before.drawn_px);
}

#[gpui_kit::test]
fn zoomed_in_only_the_pages_on_screen_are_drawn(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    assert!(window.on_screen().draws_beside);
    window.press("cmd-=");
    assert!(!window.on_screen().draws_beside);
}

#[gpui_kit::test]
fn a_click_on_a_thumbnail_goes_to_its_page(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.on_screen();
    window.click("thumbnails");
    window.on_screen();
    window.click_middle("thumb-3");
    assert_eq!(window.on_screen().page, 4);
    window.click_middle("thumb-1");
    assert_eq!(window.on_screen().page, 2);
}

#[gpui_kit::test]
fn typing_a_search_keeps_the_file_in_the_preview(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.on_screen();
    window.press("/");
    window.cx.update(|window, cx| window.input("b", cx));
    window.cx.run_until_parked();
    assert!(!window.list_has_keyboard());
    assert_eq!(window.preview_file().as_deref(), Some("a.pdf"));
}

#[gpui_kit::test]
fn an_edited_file_keeps_its_page_zoom_and_turn(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.on_screen();
    window.press("cmd-r");
    window.press("cmd-r");
    for _ in 0..4 {
        window.press("pagedown");
    }
    let before = window.all_drawn();
    assert!(before.page > 1);

    fs::write(window.path_of("a.pdf"), blank_pdf(11, A4)).unwrap();
    window.press("cmd-=");
    let after = window.wait_until(|shown| shown.pages == 11 && shown.missing == 0);
    assert_eq!((after.page, after.percent), (before.page, 125.0));
    assert_eq!(after.turns, 2);
}

#[gpui_kit::test]
fn the_empty_page_is_where_the_first_page_comes(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.click("expand-preview");
    window.on_screen();
    window.click("thumbnails");
    // The file can't open before the test lets the results in.
    window.cx.update(|window, cx| window.press("down", cx));
    let empty = window.bounds("empty-page");
    window.on_screen();
    let page = window.bounds("page-0");
    assert_eq!(empty.origin, page.origin);
    assert_eq!(empty.size.width, page.size.width);
}

/// Two of these fit in the view, and the page in the middle was named before.
#[gpui_kit::test]
fn the_count_starts_at_1_and_ends_at_12_with_low_pages(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_pages(cx, WIDE, (842, 595));
    assert_eq!(window.on_screen().page, 1);
    window.press("end");
    assert_eq!(window.on_screen().page, 12);
    window.click("thumbnails");
    window.on_screen();
    window.press("home");
    window.click_middle("thumb-3");
    assert_eq!(window.on_screen().page, 4);
}

#[gpui_kit::test]
fn a_file_the_user_renames_or_moves_stays_open_at_its_page(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.on_screen();
    for _ in 0..4 {
        window.press("pagedown");
    }
    let page = window.on_screen().page;
    assert!(page > 1);
    window.rename("a.pdf", "z.pdf");
    window.check_file("z.pdf");
    // The folder it goes to is shut.
    window.act(FileAction::Move {
        files: vec![window.path_of("z.pdf")],
        target: window.path_of("visa"),
    });
    window.check_file("visa/z.pdf");
    for name in ["z.pdf", "a.pdf"] {
        window.press("cmd-z");
        window.wait_for("the undo", |window| !window.is_acting());
        window.cx.run_until_parked();
        window.check_file(name);
    }
    assert_eq!(window.on_screen().page, page);
}

#[gpui_kit::test]
fn a_new_name_the_search_hides_keeps_the_file_in_the_preview(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.on_screen();
    // It still matches, so the folder stays in the list.
    window.rename("b.pdf", "aa.pdf");
    window.press("/");
    window.paste("a.pdf");
    window.press("enter");
    window.go_to("a.pdf", "down");
    window.rename("a.pdf", "z.pdf");
    assert_eq!(window.picked_path(), None);
    assert_eq!(window.preview_file().as_deref(), Some("z.pdf"));
}

#[gpui_kit::test]
fn an_undo_that_leaves_an_edited_file_alone_stays_on_it(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.on_screen();
    window.rename("a.pdf", "z.pdf");
    fs::write(window.path_of("z.pdf"), blank_pdf(11, A4)).unwrap();
    window.press("cmd-z");
    window.wait_for("the undo", |window| !window.is_acting());
    window.cx.run_until_parked();
    let status = window.status();
    assert!(status.contains("Kept, it was edited after"), "{status}");
    assert!(status.contains("z.pdf"), "{status}");
    window.check_file("z.pdf");
}

/// The first undo is refused, so the second takes the file back over both renames.
#[gpui_kit::test]
fn an_undo_after_a_refused_one_is_followed_too(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.on_screen();
    window.rename("a.pdf", "x.pdf");
    window.rename("x.pdf", "y.pdf");
    fs::write(window.path_of("x.pdf"), blank_pdf(1, A4)).unwrap();
    for name in ["y.pdf", "a.pdf"] {
        window.press("cmd-z");
        window.wait_for("the undo", |window| !window.is_acting());
        window.cx.run_until_parked();
        window.check_file(name);
    }
}
