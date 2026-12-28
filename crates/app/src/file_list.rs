//! The file list view: the filter (drawn in the top bar), the folder tree and the
//! keyboard selection. The rows come from the [`Library`]; this view only arranges and
//! filters them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, FocusHandle, Pixels, Point, ScrollStrategy,
    SharedString, Subscription, UniformListScrollHandle, Window,
};

use crate::keymap::{ApplyPlan, OpenInQuickLook};
use crate::library::{Library, LibraryEvent};
use crate::rows::{Row, filter_rows, select_next, select_prev};
use crate::selection::Selection;
use crate::tree::{
    Guides, KeyMove, Line, LineKind, OpenFolders, Tree, breadcrumb, key_left, key_right, line_path,
};
use crate::user_actions::{Moved, new_path};

mod edit;
mod menu;
mod type_menu;
mod view;

pub use edit::FileListEvent;

pub struct FileList {
    library: Entity<Library>,
    // `Rc` so each render hands the list closure a cheap pointer, not a copy of every row.
    rows: Rc<[Row]>,
    /// The rows arranged under the added folders; rebuilt each time the rows change.
    tree: Rc<Tree>,
    /// Which folders the user opened or shut; kept across list reads for the session.
    open: OpenFolders,
    /// The filter's result, one flag per row; `None` when the filter is empty.
    matches: Option<Vec<bool>>,
    /// What the list shows: folders and files, flattened so only on-screen lines are drawn.
    lines: Rc<[Line]>,
    /// The guide lines drawn before each line, worked out with `lines`.
    guides: Rc<[Guides]>,
    /// Indices into `lines`.
    selection: Selection,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    filter: Entity<InputState>,
    /// The columns there is room for beside the names.
    fitting: view::Fitting,
    /// What ⌘C or ⌘X picked, for ⌘V.
    clipboard: Option<edit::Clipboard>,
    /// The file whose name is being edited, if any.
    renaming: Option<edit::Renaming>,
    /// The folder that gets the files being dragged in from Finder, while they are over the list.
    drop_target: Option<PathBuf>,
    /// Where the pointer is while files are dragged in from Finder.
    drag_at: Option<Point<Pixels>>,
    /// Whether it moved there with the last event.
    drag_moved: bool,
    /// The files being dragged are from the list itself.
    drag_inside: bool,
    /// What the user had selected and searched for at the last drop.
    place_at_drop: Option<Place>,
    /// Dropped files that are in the list, but not selected yet as another drag goes on.
    arrived: Vec<PathBuf>,
    /// Files were dropped while the very first folder was being read.
    dropped_too_early: bool,
    /// Typing in the search box cleared the selection, and no line was clicked since.
    search_typed: bool,
    _subscriptions: Vec<Subscription>,
}

/// The selected files and folders, and the search.
type Place = (Vec<PathBuf>, SharedString);

impl EventEmitter<FileListEvent> for FileList {}

/// What the list has selected, for the preview column.
pub enum Picked<'a> {
    File(&'a Row),
    /// A folder, or no line at all.
    Nothing,
    /// Nothing, but only because the user typed a search: the last file stays in the preview.
    SearchTyped,
}

impl FileList {
    pub fn new(library: Entity<Library>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        // Focus the list straight away, or ↑/↓ would do nothing until the user clicks it.
        focus.focus(window, cx);
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let subscriptions = vec![
            cx.subscribe_in(&filter, window, Self::on_filter_event),
            cx.subscribe_in(&library, window, |list, _, event, window, cx| {
                if let LibraryEvent::RowsChanged {
                    keep_scroll,
                    moved,
                    dropped,
                } = event
                {
                    list.rows_changed(*keep_scroll, moved, cx);
                    if !dropped.is_empty() && list.is_as_at_drop(cx) {
                        list.arrived.extend_from_slice(dropped);
                        list.show_arrived(window, cx);
                    }
                }
            }),
            // The empty-list message depends on whether an index run is going.
            cx.observe(&library, |_, _, cx| cx.notify()),
        ];
        Self {
            library,
            rows: Rc::from(Vec::new()),
            tree: Rc::new(Tree::default()),
            open: OpenFolders::default(),
            matches: None,
            lines: Rc::from(Vec::new()),
            guides: Rc::from(Vec::new()),
            selection: Selection::default(),
            scroll: UniformListScrollHandle::new(),
            focus,
            filter,
            fitting: view::Fitting::in_list(f32::MAX),
            clipboard: None,
            renaming: None,
            drop_target: None,
            drag_at: None,
            drag_moved: false,
            drag_inside: false,
            place_at_drop: None,
            arrived: Vec::new(),
            dropped_too_early: false,
            search_typed: false,
            _subscriptions: subscriptions,
        }
    }

    /// The filter box; the top bar draws it, the list owns it.
    pub fn filter(&self) -> Entity<InputState> {
        self.filter.clone()
    }

    /// The folders above the selected line, for the top bar.
    pub fn breadcrumb(&self) -> Vec<String> {
        breadcrumb(&self.tree, &self.lines, self.selection.head())
    }

    /// How many lines are selected, for the footer.
    pub fn selected_count(&self) -> usize {
        self.selection.count()
    }

    /// The list's keyboard focus. The preview uses it while the list is hidden, so the keys
    /// go on working.
    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    /// The width the list is about to be drawn at.
    pub fn set_width(&mut self, width: f32) {
        self.fitting = view::Fitting::in_list(width);
    }

    /// Gives the list the keyboard, so ↑/↓ work.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    /// The rows are read again after every run, index and file action, so the selection is
    /// found again by path, not reset. It goes along with the files the user `moved`.
    fn rows_changed(&mut self, keep_scroll: bool, moved: &[Moved], cx: &mut Context<Self>) {
        let old_head = self.selection.head().and_then(|ix| self.path_of(ix));
        let head = old_head.clone().map(|path| new_path(path, moved));
        let marked: Vec<PathBuf> = self
            .selection
            .marked()
            .filter_map(|ix| self.path_of(ix))
            .map(|path| new_path(path, moved))
            .collect();
        let library = self.library.read(cx);
        let head_moved = head.as_ref().filter(|_| head != old_head).cloned();
        if let Some(path) = &head_moved {
            self.open.open_to(path, &library.settings().folders);
        }
        self.rows = library.rows();
        self.tree = Rc::new(Tree::build(
            &library.settings().folders,
            &self.rows,
            library.home(),
        ));
        let query = self.filter.read(cx).value();
        self.matches = match_flags(&self.rows, &query);
        self.refresh_lines();
        self.selection = reselect(&self.tree, &self.rows, &self.lines, head, &marked);
        // The search hides the new name. The preview keeps the file, as while typing a search.
        if head_moved.is_some() && self.matches.is_some() && self.picked_path() != head_moved {
            self.selection.clear();
            self.search_typed = true;
        }
        if keep_scroll {
            cx.notify();
        } else {
            self.show_head(cx);
        }
    }

    fn place(&self, cx: &Context<Self>) -> Place {
        let selected = self.selection.marked();
        let selected = selected.filter_map(|ix| self.path_of(ix)).collect();
        (selected, self.filter.read(cx).value())
    }

    /// False if the user went on with something else after the drop. It must not be lost.
    fn is_as_at_drop(&self, cx: &Context<Self>) -> bool {
        self.renaming.is_none() && self.place_at_drop == Some(self.place(cx))
    }

    /// Waits while something is dragged, as the selected line decides where files go.
    fn show_arrived(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if cx.has_active_drag() {
            return;
        }
        let files = std::mem::take(&mut self.arrived);
        if !files.is_empty() && self.is_as_at_drop(cx) {
            self.show_dropped(&files, window, cx);
            // Another drop may still be on its way.
            self.place_at_drop = Some(self.place(cx));
        }
    }

    /// Selects the copies of files dropped from Finder: opens their folder and clears a search
    /// that hides one of them.
    fn show_dropped(&mut self, files: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        let library = self.library.read(cx);
        for file in files {
            self.open.open_to(file, &library.settings().folders);
        }
        self.clear_search_hiding(files, window, cx);
        self.refresh_lines();
        self.selection = reselect(&self.tree, &self.rows, &self.lines, None, files);
        self.search_typed = false;
        self.show_head(cx);
    }

    /// Clears the search if it hides one of these files. The caller refreshes the lines.
    fn clear_search_hiding(
        &mut self,
        files: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let matches = self.matches.as_ref();
        if matches.is_some_and(|matches| hides_one(&self.rows, matches, files)) {
            // This sends no `Change`, so `apply_filter` does not run.
            self.filter
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.matches = None;
        }
    }

    fn path_of(&self, ix: usize) -> Option<PathBuf> {
        let line = self.lines.get(ix)?;
        line_path(&self.tree, &self.rows, line).map(Path::to_path_buf)
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let query = self.filter.read(cx).value();
        self.matches = match_flags(&self.rows, &query);
        self.refresh_lines();
        // The old selection points into the old list; start again from the top.
        self.selection.clear();
        self.search_typed = true;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn refresh_lines(&mut self) {
        let lines = self.tree.flatten(&self.open, self.matches.as_deref());
        self.guides = crate::tree::guides(&lines).into();
        self.lines = lines.into();
    }

    /// Opens or shuts the folder on line `ix`. While filtering, every folder with a match
    /// is shown open, so there is nothing to toggle.
    fn toggle_folder(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.matches.is_some() {
            return;
        }
        let Some(LineKind::Folder { folder, open }) = self.lines.get(ix).map(|line| line.kind)
        else {
            return;
        };
        let path = self.tree.folder_path(folder).to_path_buf();
        self.open.set(&path, !open);
        // Lines below `ix` move, so a wider selection would point at the wrong lines.
        self.refresh_lines();
        self.select(Some(ix), cx);
    }

    fn select(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        self.selection.select_one(index);
        self.show_head(cx);
    }

    /// Keeps the keyboard's line on screen; Nearest avoids jumping when it is already visible.
    fn show_head(&mut self, cx: &mut Context<Self>) {
        if let Some(ix) = self.selection.head() {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn select_next(&mut self, cx: &mut Context<Self>) {
        let next = select_next(self.selection.head(), self.lines.len());
        self.select(next, cx);
    }

    fn select_prev(&mut self, cx: &mut Context<Self>) {
        let prev = select_prev(self.selection.head(), self.lines.len());
        self.select(prev, cx);
    }

    /// ↑/↓ outside the list: the next or previous file, past any folder.
    pub fn select_file_beside(&mut self, down: bool, cx: &mut Context<Self>) {
        let file = file_beside(&self.lines, self.selection.head(), down);
        if file.is_some() {
            self.select(file, cx);
        }
    }

    /// Shift-↑/↓.
    fn grow_selection(&mut self, down: bool, cx: &mut Context<Self>) {
        self.selection.grow(down, self.lines.len());
        self.show_head(cx);
    }

    /// ⌘A: every line the list shows, so a filter limits it.
    fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selection.select_all(self.lines.len());
        cx.notify();
    }

    fn collapse_selection(&mut self, cx: &mut Context<Self>) {
        self.selection.collapse();
        cx.notify();
    }

    /// A click on line `ix`: Shift takes the range, ⌘ adds or removes the line. Ctrl is
    /// left alone, as ctrl-click is the Mac's right-click.
    fn click_line(&mut self, ix: usize, shift: bool, cmd: bool, cx: &mut Context<Self>) {
        self.search_typed = false;
        if shift {
            self.selection.extend_to(ix);
        } else if cmd {
            self.selection.toggle(ix);
        } else if matches!(
            self.lines.get(ix).map(|line| line.kind),
            Some(LineKind::Folder { .. })
        ) {
            self.toggle_folder(ix, cx);
            return;
        } else {
            self.selection.select_one(Some(ix));
        }
        self.show_head(cx);
    }

    /// Right (`open`) or Left on the selected line.
    fn key_move(&mut self, open: bool, cx: &mut Context<Self>) {
        let step = if open {
            key_right(&self.lines, self.selection.head())
        } else {
            key_left(&self.lines, self.selection.head())
        };
        match step {
            KeyMove::Toggle(ix) => self.toggle_folder(ix, cx),
            KeyMove::Select(ix) => self.select(Some(ix), cx),
            KeyMove::Nothing => {}
        }
    }

    /// ⌘Y and the menu: shows the file the keyboard is on in Quick Look.
    fn quick_look_selected(&self, window: &Window) {
        if let Some(row) = selected_row(&self.lines, &self.rows, self.selection.head()) {
            window.preview_file(&row.path, &OpenInQuickLook);
        }
    }

    /// Double-click: just this line is selected, and the preview column shows it.
    fn preview_line(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.search_typed = false;
        self.selection.select_one(Some(ix));
        self.show_head(cx);
        cx.emit(FileListEvent::OpenPreview);
    }

    /// What the preview column should show.
    pub fn picked(&self) -> Picked<'_> {
        picked(
            &self.lines,
            &self.rows,
            self.selection.head(),
            self.search_typed,
        )
    }

    /// The file `picked` is about.
    pub fn picked_path(&self) -> Option<PathBuf> {
        match self.picked() {
            Picked::File(row) => Some(row.path.clone()),
            _ => None,
        }
    }

    /// Selects this file and opens its folder, unless a search hides it or it is gone.
    pub fn select_path(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.row(path).is_none() {
            return;
        }
        let library = self.library.read(cx);
        self.open.open_to(path, &library.settings().folders);
        self.refresh_lines();
        let line = (0..self.lines.len()).find(|ix| self.path_of(*ix).as_deref() == Some(path));
        if line.is_some() {
            self.select(line, cx);
        }
    }

    /// Selects this file wherever it is: opens its folder and clears a search that hides it.
    /// False if the list does not have it.
    pub fn show_file(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.row(path).is_none() {
            return false;
        }
        self.clear_search_hiding(&[path.to_path_buf()], window, cx);
        self.search_typed = false;
        self.select_path(path, cx);
        true
    }

    pub fn row(&self, path: &Path) -> Option<&Row> {
        self.rows.iter().find(|row| row.path == path)
    }

    /// Every line's file or folder, top first.
    #[cfg(test)]
    pub fn shown_paths(&self) -> Vec<PathBuf> {
        let lines = 0..self.lines.len();
        lines.filter_map(|ix| self.path_of(ix)).collect()
    }

    #[cfg(test)]
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        let lines = self.selection.marked();
        lines.filter_map(|ix| self.path_of(ix)).collect()
    }

    /// The lines marked as the place the dragged files go to.
    #[cfg(test)]
    pub fn marked_paths(&self) -> Vec<PathBuf> {
        let lines = (0..self.lines.len()).filter(|ix| self.is_in_drop_target(*ix));
        lines.filter_map(|ix| self.path_of(ix)).collect()
    }

    /// The files ↓ and ↑ reach next.
    pub fn files_beside(&self) -> Vec<PathBuf> {
        files_beside(&self.lines, &self.rows, self.selection.head())
    }

    fn on_filter_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => self.apply_filter(cx),
            // The text box takes ⌘↩ before the window's key binding sees it.
            InputEvent::PressEnter {
                secondary: true, ..
            } => window.dispatch_action(Box::new(ApplyPlan), cx),
            // Enter hands the keyboard back to the list, so ↑/↓ pick from the results.
            InputEvent::PressEnter { .. } => {
                self.focus.focus(window, cx);
                self.select(select_next(None, self.lines.len()), cx);
            }
            _ => {}
        }
    }
}

/// A selection over the rebuilt `lines`: the lines that still show `head` and `marked`.
/// If none do (another app moved the file), the nearest folder above `head` that still shows is
/// selected, so the breadcrumb stays in that folder.
fn reselect(
    tree: &Tree,
    rows: &[Row],
    lines: &[Line],
    head: Option<PathBuf>,
    marked: &[PathBuf],
) -> Selection {
    let line_of: HashMap<&Path, usize> = (0..lines.len())
        .filter_map(|ix| Some((line_path(tree, rows, &lines[ix])?, ix)))
        .collect();
    let mut selection = Selection::default();
    selection.restore(
        head.as_deref().and_then(|path| line_of.get(path).copied()),
        marked
            .iter()
            .filter_map(|path| line_of.get(path.as_path()).copied())
            .collect(),
    );
    if selection.count() == 0 {
        let folder = head
            .as_deref()
            .and_then(|path| path.ancestors().skip(1).find_map(|up| line_of.get(up)))
            .copied();
        selection.select_one(folder);
    }
    selection
}

/// The file on the selected line; none for a folder or no selection.
fn selected_row<'a>(lines: &[Line], rows: &'a [Row], selected: Option<usize>) -> Option<&'a Row> {
    match lines.get(selected?)?.kind {
        LineKind::File(row_ix) => rows.get(row_ix),
        LineKind::Folder { .. } => None,
    }
}

fn picked<'a>(
    lines: &[Line],
    rows: &'a [Row],
    selected: Option<usize>,
    search_typed: bool,
) -> Picked<'a> {
    match selected_row(lines, rows, selected) {
        Some(row) => Picked::File(row),
        None if selected.is_none() && search_typed => Picked::SearchTyped,
        None => Picked::Nothing,
    }
}

/// The nearest file below the selected line, then the nearest above; folders are skipped.
fn files_beside(lines: &[Line], rows: &[Row], selected: Option<usize>) -> Vec<PathBuf> {
    if selected.is_none() {
        return Vec::new();
    }
    [true, false]
        .into_iter()
        .filter_map(|down| selected_row(lines, rows, file_beside(lines, selected, down)))
        .map(|row| row.path.clone())
        .collect()
}

/// The line of the nearest file below (`down`) or above the selected line; with nothing
/// selected, the first file.
fn file_beside(lines: &[Line], selected: Option<usize>, down: bool) -> Option<usize> {
    let is_file = |ix: &usize| matches!(lines[*ix].kind, LineKind::File(_));
    match selected {
        Some(ix) if down => (ix + 1..lines.len()).find(is_file),
        Some(ix) => (0..ix.min(lines.len())).rev().find(is_file),
        None => (0..lines.len()).find(is_file),
    }
}

fn hides_one(rows: &[Row], matches: &[bool], files: &[PathBuf]) -> bool {
    let files: HashSet<&Path> = files.iter().map(PathBuf::as_path).collect();
    let mut rows = rows.iter().zip(matches);
    rows.any(|(row, shown)| !shown && files.contains(row.path.as_path()))
}

/// One flag per row, true where it passes the filter; none when the filter is empty.
fn match_flags(rows: &[Row], query: &str) -> Option<Vec<bool>> {
    if query.trim().is_empty() {
        return None;
    }
    let mut flags = vec![false; rows.len()];
    for ix in filter_rows(rows, query) {
        flags[ix] = true;
    }
    Some(flags)
}

#[cfg(test)]
mod tests {
    use super::*;

    use doc_packer_core::index::IndexedFile;

    fn row(name: &str) -> Row {
        let file = IndexedFile {
            path: format!("/docs/{name}").into(),
            size: 1_000,
            mtime: std::time::SystemTime::UNIX_EPOCH,
            hash: "0".repeat(64),
        };
        crate::rows::make_row(&file, None, None)
    }

    fn selected_path<'a>(lines: &[Line], rows: &'a [Row], ix: Option<usize>) -> Option<&'a Path> {
        selected_row(lines, rows, ix).map(|row| row.path.as_path())
    }

    #[test]
    fn the_files_beside_are_the_nearest_ones_past_any_folder() {
        let rows = [
            row("visa/passport.pdf"),
            row("lease.pdf"),
            row("payslip.pdf"),
        ];
        let tree = Tree::build(&["/docs".into()], &rows, None);
        let lines = open_lines(&tree); // docs/, visa/, passport, lease, payslip
        let beside = |ix| files_beside(&lines, &rows, ix);
        let [passport, lease, payslip] = ["visa/passport.pdf", "lease.pdf", "payslip.pdf"]
            .map(|name| Path::new("/docs").join(name));

        assert_eq!(beside(Some(3)), [payslip, passport.clone()]);
        assert_eq!(beside(Some(2)), std::slice::from_ref(&lease));
        assert_eq!(beside(Some(4)), [lease]);
        assert_eq!(beside(Some(0)), [passport]);
        assert!(beside(None).is_empty());
    }

    /// Comparing each file with each row takes many seconds here.
    #[test]
    fn a_very_large_drop_is_looked_up_quickly() {
        let rows: Vec<Row> = (0..10_000).map(|n| row(&format!("{n}.pdf"))).collect();
        let files = (0..3_000).map(|n| format!("/docs/new-{n}.pdf").into());
        let files: Vec<PathBuf> = files.collect();
        let started = std::time::Instant::now();
        assert!(!hides_one(&rows, &vec![false; rows.len()], &files));
        let (found, waiting) = crate::library::split_found(files, &rows);
        assert_eq!((found.len(), waiting.len()), (0, 3_000));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn typing_a_search_keeps_the_last_file_in_the_preview() {
        let rows = [row("lease.pdf")];
        let tree = Tree::build(&["/docs".into()], &rows, None);
        let lines = open_lines(&tree); // docs/, lease
        let picked = |selected, search_typed| picked(&lines, &rows, selected, search_typed);

        assert!(matches!(picked(None, true), Picked::SearchTyped));
        assert!(matches!(picked(None, false), Picked::Nothing));
        assert!(matches!(picked(Some(0), true), Picked::Nothing));
        assert!(matches!(picked(Some(1), true), Picked::File(row) if row.name == "lease.pdf"));
    }

    #[test]
    fn with_the_list_hidden_the_arrows_go_from_file_to_file() {
        let rows = [row("visa/passport.pdf"), row("lease.pdf")];
        let tree = Tree::build(&["/docs".into()], &rows, None);
        let lines = open_lines(&tree); // docs/, visa/, passport, lease
        assert_eq!(file_beside(&lines, Some(2), true), Some(3));
        assert_eq!(file_beside(&lines, Some(3), false), Some(2));
        // The first and the last file: nowhere to go.
        assert_eq!(file_beside(&lines, Some(2), false), None);
        assert_eq!(file_beside(&lines, Some(3), true), None);
        assert_eq!(file_beside(&lines, None, true), Some(2));
    }

    #[test]
    fn only_a_selected_file_line_gives_a_path_to_preview() {
        let rows = [row("passport.pdf")];
        let tree = Tree::build(&["/docs".into()], &rows, None);
        let lines = tree.flatten(&OpenFolders::default(), None);
        let file_ix = lines
            .iter()
            .position(|line| matches!(line.kind, LineKind::File(_)));
        let folder_ix = lines
            .iter()
            .position(|line| matches!(line.kind, LineKind::Folder { .. }));

        assert_eq!(
            selected_path(&lines, &rows, file_ix),
            Some(Path::new("/docs/passport.pdf"))
        );
        assert_eq!(selected_path(&lines, &rows, folder_ix), None);
        assert_eq!(selected_path(&lines, &rows, None), None);
        assert_eq!(selected_path(&lines, &rows, Some(99)), None);
    }

    #[test]
    fn with_several_selected_the_last_clicked_file_is_previewed() {
        let rows = [row("lease.pdf"), row("passport.pdf")];
        let tree = Tree::build(&["/docs".into()], &rows, None);
        let lines = tree.flatten(&OpenFolders::default(), None);
        let files: Vec<usize> = (0..lines.len())
            .filter(|&ix| matches!(lines[ix].kind, LineKind::File(_)))
            .collect();
        let mut selection = Selection::default();
        selection.select_one(Some(files[1]));
        selection.toggle(files[0]);

        assert_eq!(selection.count(), 2);
        assert_eq!(
            selected_path(&lines, &rows, selection.head()),
            Some(Path::new("/docs/lease.pdf"))
        );
    }

    fn open_lines(tree: &Tree) -> Vec<Line> {
        let mut open = OpenFolders::default();
        open.set(Path::new("/docs/visa"), true);
        tree.flatten(&open, None)
    }

    fn path_at(tree: &Tree, rows: &[Row], lines: &[Line], ix: Option<usize>) -> PathBuf {
        line_path(tree, rows, &lines[ix.unwrap()])
            .unwrap()
            .to_path_buf()
    }

    #[test]
    fn reading_the_rows_again_keeps_the_selection_and_its_breadcrumb() {
        let before = [
            row("visa/passport.pdf"),
            row("visa/evisa.pdf"),
            row("lease.pdf"),
        ];
        let tree = Tree::build(&["/docs".into()], &before, None);
        let lines = open_lines(&tree); // docs/, visa/, evisa, passport, lease
        let passport = (0..lines.len())
            .find(|&ix| path_at(&tree, &before, &lines, Some(ix)).ends_with("passport.pdf"));
        let head = Some(path_at(&tree, &before, &lines, passport));

        // A run's reload can add files and reorder rows, so every line number moves.
        let after = [
            row("lease.pdf"),
            row("visa/brp.pdf"),
            row("visa/passport.pdf"),
            row("visa/evisa.pdf"),
        ];
        let new_tree = Tree::build(&["/docs".into()], &after, None);
        let new_lines = open_lines(&new_tree);
        let selection = reselect(
            &new_tree,
            &after,
            &new_lines,
            head.clone(),
            &[head.clone().unwrap()],
        );

        assert_ne!(selection.head(), passport);
        assert_eq!(
            Some(path_at(&new_tree, &after, &new_lines, selection.head())),
            head
        );
        assert_eq!(selection.count(), 1);
        assert_eq!(
            breadcrumb(&new_tree, &new_lines, selection.head()),
            ["docs", "visa"]
        );
    }

    #[test]
    fn a_selected_folder_stays_selected_and_lines_that_left_drop_out() {
        let before = [row("visa/passport.pdf"), row("lease.pdf")];
        let tree = Tree::build(&["/docs".into()], &before, None);
        let lines = open_lines(&tree); // docs/, visa/, passport, lease
        let marked = vec![
            path_at(&tree, &before, &lines, Some(3)),
            path_at(&tree, &before, &lines, Some(1)),
        ];

        let after = [row("visa/passport.pdf")];
        let new_tree = Tree::build(&["/docs".into()], &after, None);
        let new_lines = open_lines(&new_tree); // docs/, visa/, passport
        let selection = reselect(
            &new_tree,
            &after,
            &new_lines,
            Some(marked[0].clone()),
            &marked,
        );

        // lease.pdf is gone, so the keyboard moves to the visa folder, still selected.
        assert_eq!(selection.head(), Some(1));
        assert_eq!(selection.count(), 1);
        assert_eq!(
            breadcrumb(&new_tree, &new_lines, selection.head()),
            ["docs", "visa"]
        );
    }

    #[test]
    fn a_renamed_file_leaves_its_folder_selected() {
        let before = [row("visa/passport.pdf"), row("lease.pdf")];
        let tree = Tree::build(&["/docs".into()], &before, None);
        let lines = open_lines(&tree); // docs/, visa/, passport, lease
        let head = path_at(&tree, &before, &lines, Some(2));

        let after = [row("visa/passport-2024.pdf"), row("lease.pdf")];
        let new_tree = Tree::build(&["/docs".into()], &after, None);
        let new_lines = open_lines(&new_tree);
        let selection = reselect(&new_tree, &after, &new_lines, Some(head.clone()), &[head]);

        assert_eq!(selection.head(), Some(1));
        assert_eq!(selection.count(), 1);
        assert_eq!(
            breadcrumb(&new_tree, &new_lines, selection.head()),
            ["docs", "visa"]
        );
    }

    #[test]
    fn with_a_filter_a_file_that_no_longer_matches_leaves_its_folder_selected() {
        let before = [row("visa/passport.pdf"), row("visa/evisa.pdf")];
        let tree = Tree::build(&["/docs".into()], &before, None);
        let lines = tree.flatten(&OpenFolders::default(), Some(&[true, true]));
        let passport = (0..lines.len())
            .find(|&ix| path_at(&tree, &before, &lines, Some(ix)).ends_with("passport.pdf"));
        let head = path_at(&tree, &before, &lines, passport);

        // The reload keeps the filter on; passport.pdf is still indexed but now hidden.
        let flags = [false, true];
        let new_lines = tree.flatten(&OpenFolders::default(), Some(&flags));
        let selection = reselect(&tree, &before, &new_lines, Some(head.clone()), &[head]);

        assert_eq!(
            breadcrumb(&tree, &new_lines, selection.head()),
            ["docs", "visa"]
        );
        assert!(matches!(
            new_lines[selection.head().unwrap()].kind,
            LineKind::Folder { .. }
        ));
    }

    #[test]
    fn with_its_whole_folder_gone_nothing_is_selected() {
        let before = [row("visa/passport.pdf")];
        let tree = Tree::build(&["/docs".into()], &before, None);
        let lines = open_lines(&tree);
        let head = path_at(&tree, &before, &lines, Some(2));

        // The added folder was removed in Settings: no rows, no lines.
        let new_tree = Tree::build(&[], &[], None);
        let new_lines = open_lines(&new_tree);
        let selection = reselect(&new_tree, &[], &new_lines, Some(head.clone()), &[head]);

        assert_eq!(selection.head(), None);
        assert_eq!(selection.count(), 0);
        assert!(breadcrumb(&new_tree, &new_lines, selection.head()).is_empty());
    }

    #[test]
    fn an_empty_filter_gives_no_flags() {
        let rows = [row("passport.pdf"), row("lease.pdf")];
        assert_eq!(match_flags(&rows, "  "), None);
    }

    #[test]
    fn a_filter_flags_the_matching_rows() {
        let rows = [row("passport.pdf"), row("lease.pdf")];
        assert_eq!(match_flags(&rows, "lease"), Some(vec![false, true]));
    }
}
