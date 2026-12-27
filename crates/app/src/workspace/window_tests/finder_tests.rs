//! Files dragged in from Finder can be dropped anywhere on the list.

use gpui_kit::{ExternalPaths, FileDropEvent};

use super::form_tests::NAME;
use super::*;

/// What a test drags in, and where from.
struct Finder(TempDir);

impl Finder {
    fn with(names: &[&str]) -> Finder {
        let dir = TempDir::new().unwrap();
        for name in names {
            fs::write(dir.path().join(name), blank_pdf(1, A4)).unwrap();
        }
        Finder(dir)
    }

    fn files(&self) -> ExternalPaths {
        let files = fs::read_dir(self.0.path()).unwrap();
        ExternalPaths(files.map(|file| file.unwrap().path()).collect())
    }
}

impl TestWindow {
    fn nothing_selected(cx: &mut TestAppContext) -> TestWindow {
        let mut window = TestWindow::open(cx, WIDE);
        window.select_nothing();
        window
    }

    /// No line is selected and the preview is shut.
    fn select_nothing(&mut self) {
        self.press("space");
        self.type_search("a");
        self.type_search("");
        assert_eq!(self.selected(), Vec::<PathBuf>::new());
    }

    /// What the user types in the search box.
    fn type_search(&mut self, text: &str) {
        self.cx.update(|window, cx| {
            let filter = self.workspace.read(cx).file_list.read(cx).filter();
            filter.update(cx, |input, cx| {
                input.set_value(text.to_string(), window, cx);
                cx.emit(gpui_kit::component::input::InputEvent::Change);
            });
        });
        self.cx.run_until_parked();
    }

    fn drag_in(&mut self, finder: &Finder, position: Point<Pixels>) {
        self.cx.update(|window, cx| window.render_frame(cx));
        self.cx.simulate_event(FileDropEvent::Entered {
            position,
            paths: finder.files(),
        });
        self.cx.update(|window, cx| window.render_frame(cx));
    }

    fn drag_on(&mut self, position: Point<Pixels>) {
        self.cx.simulate_event(FileDropEvent::Pending { position });
        self.cx.update(|window, cx| window.render_frame(cx));
    }

    /// Lets go of the files and waits until the list has them.
    fn let_go(&mut self, position: Point<Pixels>) {
        self.cx.simulate_event(FileDropEvent::Submit { position });
        self.wait_for("the copy", |window| !window.is_acting());
        self.index_now();
    }

    /// What the folder watcher starts a moment after a change.
    fn index_now(&mut self) {
        self.cx.update(|_, cx| {
            let library = self.workspace.read(cx).library.clone();
            library.update(cx, |library, cx| {
                if !library.is_busy() {
                    library.start_sync(cx);
                }
            });
        });
        self.wait_for("the index", |window| {
            let library = window.workspace.clone();
            window
                .cx
                .update(|_, cx| !library.read(cx).library.read(cx).is_busy())
        });
    }

    fn drop_at(&mut self, finder: &Finder, position: Point<Pixels>) {
        self.drag_in(finder, position);
        self.let_go(position);
    }

    fn line_ix(&mut self, name: &str) -> usize {
        let path = self.path_of(name);
        self.cx.update(|window, cx| window.render_frame(cx));
        let ix = self.shown().iter().position(|shown| *shown == path);
        ix.unwrap_or_else(|| panic!("{name} is not shown"))
    }

    /// The middle of this file's or folder's line.
    fn line(&mut self, name: &str) -> Point<Pixels> {
        let ix = self.line_ix(name);
        self.cx
            .update(|window, _| window.find(ix).bounds().center())
    }

    /// Far below the last line, but still in the list.
    fn empty_space(&self) -> Point<Pixels> {
        point(px(200.0), px(650.0))
    }

    fn shown(&mut self) -> Vec<PathBuf> {
        self.cx.update(|_, cx| {
            let list = self.workspace.read(cx).file_list.read(cx);
            list.shown_paths()
        })
    }

    fn selected(&mut self) -> Vec<PathBuf> {
        self.cx.update(|_, cx| {
            let list = self.workspace.read(cx).file_list.read(cx);
            list.selected_paths()
        })
    }

    /// The lines marked as the place the files go to.
    fn marked(&mut self) -> Vec<PathBuf> {
        self.cx.update(|_, cx| {
            let list = self.workspace.read(cx).file_list.read(cx);
            list.marked_paths()
        })
    }

    fn files_in_folder(&self) -> usize {
        fs::read_dir(self._dirs[0].path()).unwrap().count()
    }

    fn paths(&self, names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(|name| self.path_of(name)).collect()
    }
}

#[gpui_kit::test]
fn a_drop_on_a_line_goes_into_its_folder(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    let visa = window.line("visa");
    let finder = Finder::with(&["new.pdf"]);
    window.drag_in(&finder, visa);
    assert_eq!(window.marked(), window.paths(&["visa"]));
    window.let_go(visa);
    assert!(window.path_of("visa/new.pdf").exists());
    // The folder was shut.
    assert_eq!(window.selected(), window.paths(&["visa/new.pdf"]));
    window.check_file("visa/new.pdf");

    // On a file: into the folder it is in, and that folder is marked.
    let c = window.line("visa/c.pdf");
    let finder = Finder::with(&["more.pdf"]);
    window.drag_in(&finder, c);
    let folder = window.paths(&["visa", "visa/c.pdf", "visa/new.pdf"]);
    assert_eq!(window.marked(), folder);
    window.let_go(c);
    assert_eq!(window.selected(), window.paths(&["visa/more.pdf"]));
    assert_eq!(window.marked(), Vec::<PathBuf>::new());
}

#[gpui_kit::test]
fn a_drop_on_empty_space_goes_into_the_selected_folder(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    let visa = window.line("visa");
    window.cx.simulate_click(visa, Modifiers::default());
    window.cx.run_until_parked();
    let empty = window.empty_space();
    let finder = Finder::with(&["new.pdf"]);
    window.drag_in(&finder, empty);
    assert_eq!(window.marked(), window.paths(&["visa", "visa/c.pdf"]));
    // The marks follow the pointer, also out of the list.
    let a = window.line("a.pdf");
    window.drag_on(a);
    assert!(window.marked().contains(&window.path_of("a.pdf")));
    window.drag_on(point(px(WIDE - 100.0), px(400.0)));
    assert_eq!(window.marked(), Vec::<PathBuf>::new());
    window.drag_on(empty);
    window.let_go(empty);
    assert!(window.path_of("visa/new.pdf").exists());
    assert_eq!(window.selected(), window.paths(&["visa/new.pdf"]));
}

#[gpui_kit::test]
fn with_nothing_selected_a_drop_goes_into_the_first_folder(cx: &mut TestAppContext) {
    let mut window = TestWindow::nothing_selected(cx);
    let empty = window.empty_space();
    let finder = Finder::with(&["x.pdf", "y.pdf"]);
    window.drag_in(&finder, empty);
    assert!(window.marked().contains(&window.path_of("a.pdf")));
    window.let_go(empty);
    assert_eq!(window.selected(), window.paths(&["x.pdf", "y.pdf"]));
}

#[gpui_kit::test]
fn a_dropped_file_shows_even_if_a_search_hides_it(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.type_search("b.pdf");
    let empty = window.empty_space();
    window.drop_at(&Finder::with(&["new.pdf"]), empty);
    assert_eq!(window.selected(), window.paths(&["new.pdf"]));
    window.check_file("new.pdf");
}

/// A clash gives the copy another name, and that one is selected.
#[gpui_kit::test]
fn a_dropped_file_with_a_taken_name_is_selected_too(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    let b = window.line("b.pdf");
    window.drop_at(&Finder::with(&["b.pdf"]), b);
    assert_eq!(window.selected(), window.paths(&["b-2.pdf"]));
}

#[gpui_kit::test]
fn a_drop_leaves_a_form_with_unsaved_values_open(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.click_middle(NAME);
    window.type_text("Jordan");
    let b = window.line("b.pdf");
    window.drop_at(&Finder::with(&["new.pdf"]), b);
    assert!(!window.cx.has_pending_prompt());
    assert_eq!(window.selected(), window.paths(&["new.pdf"]));
    assert_eq!(window.preview_file().as_deref(), Some("a.pdf"));

    // The user wants to see it: now it asks.
    let ix = window.line_ix("new.pdf");
    window.cx.update(|window, cx| window.double_click(ix, cx));
    window.cx.run_until_parked();
    assert!(window.cx.has_pending_prompt());
    window.cx.simulate_prompt_answer("Discard");
    window.cx.run_until_parked();
    window.check_file("new.pdf");
}

/// The folder added first is last by name.
#[gpui_kit::test]
fn with_two_folders_and_nothing_selected_the_first_added_one_gets_the_files(
    cx: &mut TestAppContext,
) {
    let second = tempfile::Builder::new().prefix(".a").tempdir().unwrap();
    let second_path = second.path().canonicalize().unwrap();
    fs::write(second_path.join("s.pdf"), blank_pdf(1, A4)).unwrap();
    let folders = [second_path.clone()];
    let mut window = TestWindow::with_more_folders(cx, WIDE, A4, blank_pdf(1, A4), &folders);
    window.select_nothing();
    assert!(window.shown().contains(&second_path.join("s.pdf")));

    let empty = window.empty_space();
    let finder = Finder::with(&["new.pdf"]);
    window.drag_in(&finder, empty);
    let marked = window.marked();
    assert!(marked.contains(&window.path_of("a.pdf")));
    assert!(!marked.contains(&second_path));
    window.let_go(empty);
    assert!(window.path_of("new.pdf").exists());
    assert!(!second_path.join("new.pdf").exists());
}

#[gpui_kit::test]
fn a_drop_undone_at_once_is_forgotten(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    let b = window.line("b.pdf");
    let finder = Finder::with(&["new.pdf"]);
    window.drag_in(&finder, b);
    window
        .cx
        .simulate_event(FileDropEvent::Submit { position: b });
    window.wait_for("the copy", |window| !window.is_acting());
    window.press("cmd-z");
    window.wait_for("the undo", |window| !window.is_acting());
    assert!(!window.path_of("new.pdf").exists());

    // Another file with that name, not dropped here.
    fs::write(window.path_of("new.pdf"), blank_pdf(1, A4)).unwrap();
    window.index_now();
    assert!(window.shown().contains(&window.path_of("new.pdf")));
    assert_eq!(window.selected(), window.paths(&["a.pdf"]));
}

#[gpui_kit::test]
fn with_no_folder_the_footer_says_to_add_one(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    let root = window._dirs[0].path().canonicalize().unwrap();
    window.cx.update(|_, cx| {
        let library = window.workspace.read(cx).library.clone();
        library.update(cx, |library, cx| library.remove_folder(root, cx));
    });
    window.wait_for("the empty list", |window| {
        let workspace = window.workspace.clone();
        window.cx.update(|_, cx| {
            let library = workspace.read(cx).library.read(cx);
            library.settings().folders.is_empty() && !library.is_busy()
        })
    });
    let before = window.files_in_folder();
    let empty = window.empty_space();
    window.drop_at(&Finder::with(&["new.pdf"]), empty);
    assert_eq!(window.status(), "Add a folder first (⌘O)");
    assert_eq!(window.files_in_folder(), before);
}

#[gpui_kit::test]
fn a_drop_on_a_list_without_documents_goes_into_its_folder(cx: &mut TestAppContext) {
    let mut window = TestWindow::nothing_selected(cx);
    for name in ["a.pdf", "b.pdf", "visa/c.pdf"] {
        fs::remove_file(window.path_of(name)).unwrap();
    }
    window.index_now();
    assert!(!window.shown().contains(&window.path_of("a.pdf")));
    let empty = window.empty_space();
    window.drop_at(&Finder::with(&["new.pdf"]), empty);
    assert_eq!(window.selected(), window.paths(&["new.pdf"]));
}

#[gpui_kit::test]
fn dragging_inside_the_list_moves_only_onto_a_line(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    // Files from Finder came over the list and left the window again.
    let visa = window.line("visa");
    let finder = Finder::with(&["new.pdf"]);
    window.drag_in(&finder, visa);
    window.cx.simulate_event(FileDropEvent::Exited);
    window.cx.update(|window, cx| window.render_frame(cx));
    assert_eq!(window.marked(), Vec::<PathBuf>::new());

    let (b, empty) = (window.line("b.pdf"), window.empty_space());
    window.cx.update(|window, cx| window.drag(b, empty, cx));
    window.cx.run_until_parked();
    assert!(!window.is_acting() && window.path_of("b.pdf").exists());

    window.cx.update(|window, cx| window.drag(b, visa, cx));
    window.wait_for("the move", |window| !window.is_acting());
    assert!(window.path_of("visa/b.pdf").exists());
    assert!(!window.path_of("b.pdf").exists());
}

#[gpui_kit::test]
fn in_a_long_list_the_dropped_file_comes_into_view(cx: &mut TestAppContext) {
    let mut window = TestWindow::nothing_selected(cx);
    let names: Vec<String> = (10..50).map(|n| format!("m{n}.pdf")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let empty = window.empty_space();
    window.drop_at(&Finder::with(&names), empty);
    assert_eq!(window.selected(), window.paths(&names));

    let list_bottom = px(780.0);
    window.drop_at(&Finder::with(&["z.pdf"]), empty);
    // Only lines on the screen are drawn, so `line` finds no other.
    assert!(window.line("z.pdf").y < list_bottom);
    assert_eq!(window.selected(), window.paths(&["z.pdf"]));
}
