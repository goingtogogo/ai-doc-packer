//! The file list view: the filter box, the folder tree and the keyboard selection. The
//! rows come from the [`Library`]; this view only arranges and filters them.

use std::rc::Rc;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    AppContext as _, Context, Entity, FocusHandle, ScrollStrategy, Subscription,
    UniformListScrollHandle, Window,
};

use crate::keymap::ApplyPlan;
use crate::library::{Library, LibraryEvent};
use crate::rows::{Row, filter_rows, select_next, select_prev};
use crate::tree::{KeyMove, Line, LineKind, OpenFolders, Tree, key_left, key_right};

mod view;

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
    /// How many rows pass the filter, for the status line.
    match_count: usize,
    /// What the list shows: folders and files, flattened so only on-screen lines are drawn.
    lines: Rc<[Line]>,
    /// Index into `lines`.
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    filter: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl FileList {
    pub fn new(library: Entity<Library>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        // Focus the list straight away, or ↑/↓ would do nothing until the user clicks it.
        focus.focus(window, cx);
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter ( / )"));
        let subscriptions = vec![
            cx.subscribe_in(&filter, window, Self::on_filter_event),
            cx.subscribe(&library, |list, _, event, cx| {
                if matches!(event, LibraryEvent::RowsChanged) {
                    list.rows_changed(cx)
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
            match_count: 0,
            lines: Rc::from(Vec::new()),
            selected: None,
            scroll: UniformListScrollHandle::new(),
            focus,
            filter,
            _subscriptions: subscriptions,
        }
    }

    /// `(matching, total)` row counts, for the status line.
    pub fn counts(&self) -> (usize, usize) {
        (self.match_count, self.rows.len())
    }

    /// Gives the list the keyboard, so ↑/↓ work.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    fn rows_changed(&mut self, cx: &mut Context<Self>) {
        let library = self.library.read(cx);
        self.rows = library.rows();
        self.tree = Rc::new(Tree::build(
            &library.settings().folders,
            &self.rows,
            library.home(),
        ));
        self.apply_filter(cx);
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let query = self.filter.read(cx).value();
        (self.match_count, self.matches) = match_flags(&self.rows, &query);
        self.refresh_lines();
        // The old selection points into the old list; start again from the top.
        self.selected = None;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn refresh_lines(&mut self) {
        self.lines = self
            .tree
            .flatten(&self.open, self.matches.as_deref())
            .into();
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
        // Lines above `ix` do not change, so the folder keeps its place and its selection.
        self.refresh_lines();
        self.select(Some(ix), cx);
    }

    fn select(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        self.selected = index;
        if let Some(ix) = index {
            // Keeps the selected row on screen; Nearest avoids jumping when it is already visible.
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn select_next(&mut self, cx: &mut Context<Self>) {
        let next = select_next(self.selected, self.lines.len());
        self.select(next, cx);
    }

    fn select_prev(&mut self, cx: &mut Context<Self>) {
        let prev = select_prev(self.selected, self.lines.len());
        self.select(prev, cx);
    }

    /// Right (`open`) or Left on the selected line.
    fn key_move(&mut self, open: bool, cx: &mut Context<Self>) {
        let step = if open {
            key_right(&self.lines, self.selected)
        } else {
            key_left(&self.lines, self.selected)
        };
        match step {
            KeyMove::Toggle(ix) => self.toggle_folder(ix, cx),
            KeyMove::Select(ix) => self.select(Some(ix), cx),
            KeyMove::Nothing => {}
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

/// How many rows pass the filter, and one flag per row; no flags when the filter is empty.
fn match_flags(rows: &[Row], query: &str) -> (usize, Option<Vec<bool>>) {
    let passing = filter_rows(rows, query);
    if query.trim().is_empty() {
        return (passing.len(), None);
    }
    let mut flags = vec![false; rows.len()];
    for ix in &passing {
        flags[*ix] = true;
    }
    (passing.len(), Some(flags))
}

#[cfg(test)]
mod tests {
    use super::*;

    use aidm_core::index::IndexedFile;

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
    fn an_empty_filter_passes_every_row_without_flags() {
        let rows = [row("passport.pdf"), row("lease.pdf")];
        assert_eq!(match_flags(&rows, "  "), (2, None));
    }

    #[test]
    fn a_filter_flags_the_matching_rows() {
        let rows = [row("passport.pdf"), row("lease.pdf")];
        assert_eq!(match_flags(&rows, "lease"), (1, Some(vec![false, true])));
    }
}
