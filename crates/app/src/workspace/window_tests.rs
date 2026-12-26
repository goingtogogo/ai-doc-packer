//! The keys and the mouse in the whole window, without a screen. Its folder and data are
//! temporary, and nothing is sent: the first-run notice is never answered.

use std::fs;
use std::time::Duration;

use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{Modifiers, TestAppContext, VisualTestContext, point, px, size};
use tempfile::TempDir;

use super::*;
use crate::indexer::{IndexJob, run_index};
use crate::preview::OnScreen;
use crate::settings::{Settings, db_path, settings_path};

/// Wide enough for all three columns, and too narrow for them.
const WIDE: f32 = 1340.0;
const SMALL: f32 = 900.0;

/// A PDF of empty A4 pages.
fn blank_pdf(pages: usize) -> String {
    let kids: String = (0..pages)
        .map(|page| format!("{} 0 R ", page + 3))
        .collect();
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!("<< /Type /Pages /Count {pages} /Kids [{kids}] >>"),
    ];
    let page = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] >>";
    objects.extend(vec![page.to_string(); pages]);

    let mut pdf = "%PDF-1.4\n".to_string();
    let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for (ix, object) in objects.iter().enumerate() {
        table += &format!("{:010} 00000 n \n", pdf.len());
        pdf += &format!("{} 0 obj\n{object}\nendobj\n", ix + 1);
    }
    let (start, size) = (pdf.len(), objects.len() + 1);
    pdf + &table + &format!("trailer << /Size {size} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n")
}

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
        for (name, pages) in [("a.pdf", 12), ("b.pdf", 2), ("visa/c.pdf", 3)] {
            fs::write(root.join(name), blank_pdf(pages)).unwrap();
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

    /// What the preview shows once its file is open, which happens on a real thread.
    fn on_screen(&mut self) -> OnScreen {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            self.cx.run_until_parked();
            let shown = self.cx.update(|window, cx| {
                window.render_frame(cx);
                self.workspace.read(cx).preview.read(cx).on_screen()
            });
            if shown.pages > 0 {
                return shown;
            }
            assert!(Instant::now() < deadline, "the file never opened");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn preview_has_keyboard(&mut self) -> bool {
        self.cx.update(|window, cx| {
            let preview = self.workspace.read(cx).preview.read(cx);
            preview.has_keyboard(window, cx)
        })
    }

    /// Clicks in the middle of the page.
    fn click_page(&mut self) {
        let preview = self.columns().preview.unwrap();
        let right = WIDE - 350.0 - 12.0;
        let at = point(px(right - preview / 2.0), px(400.0));
        self.cx.simulate_click(at, Modifiers::default());
        self.cx.run_until_parked();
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
    let before = window.on_screen().drawn_px;
    let edge = WIDE - 350.0 - 12.0 - 360.0;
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
