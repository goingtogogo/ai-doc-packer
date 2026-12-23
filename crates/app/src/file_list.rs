//! The file list view: the filter (drawn in the top bar), the folder tree or the groups by
//! type, and the keyboard selection. The rows come from the [`Library`]; this view only arranges and
//! filters them.

use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, FocusHandle, ScrollStrategy, Subscription,
    UniformListScrollHandle, Window,
};

use crate::by_type::{ShutTypes, TypeGroups};
use crate::keymap::ApplyPlan;
use crate::library::{Library, LibraryEvent};
use crate::quick_look::QuickLook;
use crate::rows::{Row, filter_rows, select_next, select_prev};
use crate::selection::Selection;
use crate::tree::{
    Guides, KeyMove, Line, LineKey, LineKind, OpenFolders, Tree, breadcrumb, key_left, key_right,
    line_key,
};

mod edit;
mod menu;
mod type_menu;
mod view;

pub use edit::FileListEvent;

/// How the list arranges the files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ListView {
    #[default]
    Folders,
    Types,
}

pub struct FileList {
    library: Entity<Library>,
    // `Rc` so each render hands the list closure a cheap pointer, not a copy of every row.
    rows: Rc<[Row]>,
    /// The rows arranged under the added folders; rebuilt each time the rows change.
    tree: Rc<Tree>,
    /// Which folders the user opened or shut; kept across list reads for the session.
    open: OpenFolders,
    view: ListView,
    /// The same rows by document type; rebuilt with `tree`.
    types: TypeGroups,
    shut_types: ShutTypes,
    /// The filter's result, one flag per row; `None` when the filter is empty.
    matches: Option<Vec<bool>>,
    /// What the list shows: folders (or types) and files, flattened so only on-screen lines are drawn.
    lines: Rc<[Line]>,
    /// The guide lines drawn before each line, worked out with `lines`.
    guides: Rc<[Guides]>,
    /// Indices into `lines`.
    selection: Selection,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    filter: Entity<InputState>,
    quick_look: QuickLook,
    /// What ⌘C or ⌘X picked, for ⌘V.
    clipboard: Option<edit::Clipboard>,
    /// The file whose name is being edited, if any.
    renaming: Option<edit::Renaming>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<FileListEvent> for FileList {}

impl FileList {
    pub fn new(library: Entity<Library>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        // Focus the list straight away, or ↑/↓ would do nothing until the user clicks it.
        focus.focus(window, cx);
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let subscriptions = vec![
            cx.subscribe_in(&filter, window, Self::on_filter_event),
            cx.subscribe(&library, |list, _, event, cx| {
                if matches!(event, LibraryEvent::RowsChanged) {
                    list.rows_changed(cx)
                }
            }),
            // The empty-list message depends on whether an index run is going.
            cx.observe(&library, |_, _, cx| cx.notify()),
            // GPUI quits without dropping views, so `Drop` alone would leave a preview up.
            cx.on_app_quit(|list, _| {
                list.quick_look.close();
                async {}
            }),
        ];
        Self {
            library,
            rows: Rc::from(Vec::new()),
            tree: Rc::new(Tree::default()),
            open: OpenFolders::default(),
            view: ListView::default(),
            types: TypeGroups::default(),
            shut_types: ShutTypes::default(),
            matches: None,
            lines: Rc::from(Vec::new()),
            guides: Rc::from(Vec::new()),
            selection: Selection::default(),
            scroll: UniformListScrollHandle::new(),
            focus,
            filter,
            quick_look: QuickLook::default(),
            clipboard: None,
            renaming: None,
            _subscriptions: subscriptions,
        }
    }

    /// The filter box; the top bar draws it, the list owns it.
    pub fn filter(&self) -> Entity<InputState> {
        self.filter.clone()
    }

    pub fn view(&self) -> ListView {
        self.view
    }

    /// The folders above the selected line, or its type, for the top bar.
    pub fn breadcrumb(&self) -> Vec<String> {
        breadcrumb(&self.tree, &self.lines, self.selection.head())
    }

    /// How many lines are selected, for the footer.
    pub fn selected_count(&self) -> usize {
        self.selection.count()
    }

    /// Gives the list the keyboard, so ↑/↓ work.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    /// Switches between folders and types; the filter and the selected files stay.
    pub fn set_view(&mut self, view: ListView, window: &mut Window, cx: &mut Context<Self>) {
        if self.view == view {
            return;
        }
        // The file being renamed may not show in the other view.
        self.cancel_rename(window, cx);
        // A drag begun in Folders must not be dropped in Types.
        cx.stop_active_drag(window);
        let selected = self.selected_keys();
        self.view = view;
        self.refresh_lines();
        self.selection = reselect(&self.tree, &self.rows, &self.lines, &selected);
        self.show_head(cx);
    }

    /// The rows are read again after every run, index and file action, so the selection
    /// (and the breadcrumb that follows it) is found again by what it shows, not reset.
    fn rows_changed(&mut self, cx: &mut Context<Self>) {
        let selected = self.selected_keys();
        let library = self.library.read(cx);
        self.rows = library.rows();
        self.tree = Rc::new(Tree::build(
            &library.settings().folders,
            &self.rows,
            library.home(),
        ));
        self.types = TypeGroups::build(&self.rows);
        let query = self.filter.read(cx).value();
        self.matches = match_flags(&self.rows, &query);
        self.refresh_lines();
        self.selection = reselect(&self.tree, &self.rows, &self.lines, &selected);
        self.show_head(cx);
    }

    fn selected_keys(&self) -> SelectedKeys {
        let key_of = |ix: usize| line_key(&self.tree, &self.rows, self.lines.get(ix)?);
        let head = self.selection.head();
        SelectedKeys {
            head: head.and_then(key_of),
            parent: head
                .and_then(|ix| self.lines.get(ix)?.parent)
                .and_then(key_of),
            marked: self.selection.marked().filter_map(key_of).collect(),
        }
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let query = self.filter.read(cx).value();
        self.matches = match_flags(&self.rows, &query);
        self.refresh_lines();
        // The old selection points into the old list; start again from the top.
        self.selection.clear();
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn refresh_lines(&mut self) {
        let matches = self.matches.as_deref();
        let lines = match self.view {
            ListView::Folders => self.tree.flatten(&self.open, matches),
            ListView::Types => self.types.flatten(&self.shut_types, matches),
        };
        self.guides = crate::tree::guides(&lines).into();
        self.lines = lines.into();
    }

    /// Opens or shuts the folder or type on line `ix`. While filtering, every one with a
    /// match is shown open, so there is nothing to toggle.
    fn toggle_line(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.matches.is_some() {
            return;
        }
        let Some(line) = self.lines.get(ix) else {
            return;
        };
        match line.kind {
            LineKind::Folder { folder, open } => {
                self.open.set(self.tree.folder_path(folder), !open);
            }
            LineKind::Type {
                doc_type,
                open: true,
                ..
            } => {
                self.shut_types.insert(doc_type);
            }
            LineKind::Type { doc_type, .. } => {
                self.shut_types.remove(&doc_type);
            }
            LineKind::File(_) => return,
        }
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
        if shift {
            self.selection.extend_to(ix);
        } else if cmd {
            self.selection.toggle(ix);
        } else if self
            .lines
            .get(ix)
            .is_some_and(|line| line.kind.is_open().is_some())
        {
            self.toggle_line(ix, cx);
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
            KeyMove::Toggle(ix) => self.toggle_line(ix, cx),
            KeyMove::Select(ix) => self.select(Some(ix), cx),
            KeyMove::Nothing => {}
        }
    }

    /// Space: preview the line the keyboard is on (the last one clicked when several
    /// are selected), or shut the preview already open.
    fn toggle_preview(&mut self) {
        if self.quick_look.is_open() {
            self.quick_look.close();
        } else if let Some(path) = selected_file(&self.lines, &self.rows, self.selection.head()) {
            self.quick_look.open(path);
        }
    }

    /// The menu's Quick Look: shows the clicked file, replacing any preview, never shuts it.
    fn show_preview(&mut self) {
        if let Some(path) = selected_file(&self.lines, &self.rows, self.selection.head()) {
            self.quick_look.open(path);
        }
    }

    /// Double-click: just this line is selected, and it is shown.
    fn preview_line(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.selection.select_one(Some(ix));
        self.show_head(cx);
        if let Some(path) = selected_file(&self.lines, &self.rows, Some(ix)) {
            self.quick_look.open(path);
        }
    }

    /// Esc: shut the preview, or let Esc go on to the next binding (closing Settings).
    fn close_preview(&mut self, cx: &mut Context<Self>) {
        if self.quick_look.is_open() {
            self.quick_look.close();
        } else {
            cx.propagate();
        }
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

/// What was selected before the lines were rebuilt.
#[derive(Debug, Default)]
struct SelectedKeys {
    head: Option<LineKey>,
    /// The folder or type heading `head` sat under.
    parent: Option<LineKey>,
    marked: Vec<LineKey>,
}

/// A selection over the rebuilt `lines`: the lines that still show what was selected.
/// If none do (a rename, a move, a new label), the folder or type `head` belongs to is
/// selected, so the breadcrumb stays there.
fn reselect(tree: &Tree, rows: &[Row], lines: &[Line], selected: &SelectedKeys) -> Selection {
    let line_of: HashMap<LineKey, usize> = (0..lines.len())
        .filter_map(|ix| Some((line_key(tree, rows, &lines[ix])?, ix)))
        .collect();
    let find = |key: &LineKey| line_of.get(key).copied();
    let mut selection = Selection::default();
    selection.restore(
        selected.head.as_ref().and_then(find),
        selected.marked.iter().filter_map(find).collect(),
    );
    if selection.count() == 0 {
        let mut nearest = None;
        if let Some(LineKey::Path(path)) = &selected.head {
            let folder = path
                .ancestors()
                .skip(1)
                .find_map(|up| find(&LineKey::Path(up.to_path_buf())));
            let type_now = rows
                .iter()
                .find(|row| row.path == *path)
                .and_then(|row| find(&LineKey::Type(row.type_id)));
            nearest = folder.or(type_now);
        }
        selection.select_one(nearest.or_else(|| selected.parent.as_ref().and_then(find)));
    }
    selection
}

/// The file on the selected line; none for a folder, a type or no selection.
fn selected_file<'a>(lines: &[Line], rows: &'a [Row], selected: Option<usize>) -> Option<&'a Path> {
    match lines.get(selected?)?.kind {
        LineKind::File(row_ix) => rows.get(row_ix).map(|row| row.path.as_path()),
        LineKind::Folder { .. } | LineKind::Type { .. } => None,
    }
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
    use crate::by_type;
    use crate::tree::line_path;
    use std::path::PathBuf;

    use doc_packer_core::index::IndexedFile;
    use doc_packer_core::types::DocType;

    fn row(name: &str) -> Row {
        let file = IndexedFile {
            path: format!("/docs/{name}").into(),
            size: 1_000,
            mtime: std::time::SystemTime::UNIX_EPOCH,
            hash: "0".repeat(64),
        };
        crate::rows::make_row(&file, None, None)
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
            selected_file(&lines, &rows, file_ix),
            Some(Path::new("/docs/passport.pdf"))
        );
        assert_eq!(selected_file(&lines, &rows, folder_ix), None);
        assert_eq!(selected_file(&lines, &rows, None), None);
        assert_eq!(selected_file(&lines, &rows, Some(99)), None);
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
            selected_file(&lines, &rows, selection.head()),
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

    fn reselect_paths(
        tree: &Tree,
        rows: &[Row],
        lines: &[Line],
        head: Option<PathBuf>,
        marked: &[PathBuf],
    ) -> Selection {
        let selected = SelectedKeys {
            head: head.map(LineKey::Path),
            parent: None,
            marked: marked.iter().cloned().map(LineKey::Path).collect(),
        };
        reselect(tree, rows, lines, &selected)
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
        let selection = reselect_paths(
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
        let selection = reselect_paths(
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
        let selection = reselect_paths(&new_tree, &after, &new_lines, Some(head.clone()), &[head]);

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
        let selection = reselect_paths(&tree, &before, &new_lines, Some(head.clone()), &[head]);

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
        let selection = reselect_paths(&new_tree, &[], &new_lines, Some(head.clone()), &[head]);

        assert_eq!(selection.head(), None);
        assert_eq!(selection.count(), 0);
        assert!(breadcrumb(&new_tree, &new_lines, selection.head()).is_empty());
    }

    /// The files under their types, with `shut` groups shut.
    fn type_lines(rows: &[Row], shut: &[Option<DocType>]) -> Vec<Line> {
        TypeGroups::build(rows).flatten(&shut.iter().copied().collect(), None)
    }

    fn key(path: &str) -> LineKey {
        LineKey::Path(path.into())
    }

    #[test]
    fn a_selected_type_and_file_stay_selected_when_the_rows_are_read_again() {
        let after = [
            by_type::tests::row("/d/id.pdf", Some(DocType::Passport), 1),
            by_type::tests::row("/d/may.pdf", Some(DocType::Payslip), 1),
        ];
        let lines = type_lines(&after, &[]); // passport, id, payslip, may
        let payslips = LineKey::Type(Some(DocType::Payslip));
        let selected = SelectedKeys {
            head: Some(payslips.clone()),
            parent: None,
            marked: vec![key("/d/id.pdf"), payslips],
        };
        let selection = reselect(&Tree::default(), &after, &lines, &selected);
        assert_eq!(selection.head(), Some(2));
        assert_eq!(selection.marked().collect::<Vec<_>>(), [1, 2]);
    }

    #[test]
    fn a_file_given_a_new_type_is_followed_to_its_new_group() {
        let after = [
            by_type::tests::row("/d/a.pdf", Some(DocType::Passport), 1),
            by_type::tests::row("/d/b.pdf", Some(DocType::Payslip), 1),
        ];
        let selected = SelectedKeys {
            head: Some(key("/d/b.pdf")),
            parent: Some(LineKey::Type(Some(DocType::Passport))),
            marked: vec![key("/d/b.pdf")],
        };
        let lines = type_lines(&after, &[]); // passport, a, payslip, b
        let selection = reselect(&Tree::default(), &after, &lines, &selected);
        assert_eq!(selection.head(), Some(3));

        // With the new group shut, its heading is selected.
        let lines = type_lines(&after, &[Some(DocType::Payslip)]); // passport, a, payslip
        let selection = reselect(&Tree::default(), &after, &lines, &selected);
        assert_eq!(selection.head(), Some(2));
    }

    #[test]
    fn a_file_renamed_in_the_types_view_leaves_its_type_selected() {
        let after = [by_type::tests::row("/d/new.pdf", Some(DocType::Payslip), 1)];
        let selected = SelectedKeys {
            head: Some(key("/d/old.pdf")),
            parent: Some(LineKey::Type(Some(DocType::Payslip))),
            marked: vec![key("/d/old.pdf")],
        };
        let lines = type_lines(&after, &[]);
        let selection = reselect(&Tree::default(), &after, &lines, &selected);
        assert_eq!(selection.head(), Some(0));
    }

    #[test]
    fn a_selected_file_is_found_again_in_the_other_view() {
        let rows = [by_type::tests::row("/docs/visa/a.pdf", None, 1)];
        let tree = Tree::build(&["/docs".into()], &rows, None);
        let selected = SelectedKeys {
            head: Some(key("/docs/visa/a.pdf")),
            parent: None,
            marked: vec![key("/docs/visa/a.pdf")],
        };
        let types = type_lines(&rows, &[]);
        assert_eq!(reselect(&tree, &rows, &types, &selected).head(), Some(1));

        // Back in Folders its folder is shut, so that folder is selected.
        let folders = tree.flatten(&OpenFolders::default(), None); // docs/, visa/
        assert_eq!(reselect(&tree, &rows, &folders, &selected).head(), Some(1));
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
