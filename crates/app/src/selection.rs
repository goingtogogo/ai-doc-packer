//! Which lines of the file list are selected: one, a Shift range, or ⌘-picked rows.
//! Plain data with no window, so every click and key can be tested on its own.
//! Indices point into the shown lines, so a shut folder's files can never be in a range.

use std::collections::BTreeSet;

#[derive(Debug, Default)]
pub struct Selection {
    /// Where a Shift range starts: the last plain or ⌘ click.
    anchor: Option<usize>,
    /// The line the keyboard is on; the breadcrumb and ←/→ follow it.
    head: Option<usize>,
    marked: BTreeSet<usize>,
}

impl Selection {
    /// The line the keyboard is on.
    pub fn head(&self) -> Option<usize> {
        self.head
    }

    pub fn contains(&self, ix: usize) -> bool {
        self.marked.contains(&ix)
    }

    pub fn count(&self) -> usize {
        self.marked.len()
    }

    /// The selected lines, top first.
    pub fn marked(&self) -> impl Iterator<Item = usize> + '_ {
        self.marked.iter().copied()
    }

    /// After the list is read again: the same lines at their new places. With the head
    /// gone, the keyboard moves to the first line still marked.
    pub fn restore(&mut self, head: Option<usize>, marked: BTreeSet<usize>) {
        self.head = head.or_else(|| marked.first().copied());
        self.anchor = self.head;
        self.marked = marked;
    }

    /// A plain click or arrow key: just this line.
    pub fn select_one(&mut self, ix: Option<usize>) {
        self.anchor = ix;
        self.head = ix;
        self.marked = ix.into_iter().collect();
    }

    /// Right-click: a line outside the selection becomes the only one; inside it, the
    /// selection stays and the keyboard moves there, so Quick Look and Rename act on it.
    pub fn point_at(&mut self, ix: usize) {
        if self.contains(ix) {
            self.head = Some(ix);
        } else {
            self.select_one(Some(ix));
        }
    }

    /// ⌘-click: adds the line, or takes it out if it was in. A Shift range starts from
    /// the clicked line either way, but the head moves to the nearest line still marked.
    pub fn toggle(&mut self, ix: usize) {
        self.anchor = Some(ix);
        if self.marked.insert(ix) {
            self.head = Some(ix);
            return;
        }
        self.marked.remove(&ix);
        self.head = self
            .marked
            .iter()
            .copied()
            .min_by_key(|&line| line.abs_diff(ix));
    }

    /// Shift-click: every line from the anchor to `ix`.
    pub fn extend_to(&mut self, ix: usize) {
        let Some(anchor) = self.anchor else {
            self.select_one(Some(ix));
            return;
        };
        self.head = Some(ix);
        self.marked = (anchor.min(ix)..=anchor.max(ix)).collect();
    }

    /// Shift-↑/↓: moves the head one line, so the range grows or shrinks.
    pub fn grow(&mut self, down: bool, len: usize) {
        if len == 0 {
            return;
        }
        let Some(head) = self.head.filter(|&head| head < len) else {
            self.select_one(Some(0));
            return;
        };
        let next = if down {
            (head + 1).min(len - 1)
        } else {
            head.saturating_sub(1)
        };
        self.extend_to(next);
    }

    /// ⌘A: every shown line.
    pub fn select_all(&mut self, len: usize) {
        if len == 0 {
            return;
        }
        self.marked = (0..len).collect();
        self.anchor = Some(0);
        self.head = Some(self.head.filter(|&head| head < len).unwrap_or(0));
    }

    /// Esc: back to the line the keyboard is on.
    pub fn collapse(&mut self) {
        self.select_one(self.head);
    }

    pub fn clear(&mut self) {
        self.select_one(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marked(selection: &Selection) -> Vec<usize> {
        selection.marked.iter().copied().collect()
    }

    #[test]
    fn a_plain_click_selects_one_line() {
        let mut selection = Selection::default();
        selection.toggle(1);
        selection.select_one(Some(4));
        assert_eq!(marked(&selection), [4]);
        assert_eq!(selection.head(), Some(4));
    }

    #[test]
    fn a_right_click_inside_the_selection_keeps_it_and_outside_replaces_it() {
        let mut selection = Selection::default();
        selection.select_one(Some(2));
        selection.extend_to(4);

        selection.point_at(3);
        assert_eq!(marked(&selection), [2, 3, 4]);
        assert_eq!(selection.head(), Some(3));

        selection.point_at(7);
        assert_eq!(marked(&selection), [7]);
        assert_eq!(selection.head(), Some(7));
    }

    #[test]
    fn shift_click_selects_the_range_from_the_last_click_either_way() {
        let mut selection = Selection::default();
        selection.select_one(Some(2));
        selection.extend_to(5);
        assert_eq!(marked(&selection), [2, 3, 4, 5]);
        selection.extend_to(0);
        assert_eq!(marked(&selection), [0, 1, 2]);
        assert_eq!(selection.head(), Some(0));
    }

    #[test]
    fn a_restored_selection_without_its_head_moves_the_keyboard_to_the_first_line() {
        let mut selection = Selection::default();
        selection.restore(None, BTreeSet::from([5, 2]));
        assert_eq!(marked(&selection), [2, 5]);
        assert_eq!(selection.head(), Some(2));
        selection.extend_to(3);
        assert_eq!(marked(&selection), [2, 3]);
    }

    #[test]
    fn shift_click_with_nothing_selected_selects_one_line() {
        let mut selection = Selection::default();
        selection.extend_to(3);
        assert_eq!(marked(&selection), [3]);
    }

    #[test]
    fn cmd_click_adds_and_removes_one_line() {
        let mut selection = Selection::default();
        selection.select_one(Some(1));
        selection.toggle(4);
        assert_eq!(marked(&selection), [1, 4]);
        selection.toggle(1);
        assert_eq!(marked(&selection), [4]);
    }

    #[test]
    fn cmd_click_off_moves_the_head_so_esc_keeps_a_marked_line() {
        let mut selection = Selection::default();
        selection.select_one(Some(0));
        selection.toggle(3);
        selection.toggle(3);
        assert_eq!(selection.head(), Some(0));
        selection.collapse();
        assert_eq!(marked(&selection), [0]);
    }

    #[test]
    fn cmd_click_off_the_last_line_leaves_no_head() {
        let mut selection = Selection::default();
        selection.select_one(Some(2));
        selection.toggle(2);
        assert_eq!(selection.head(), None);
        assert_eq!(selection.count(), 0);
    }

    #[test]
    fn shift_click_after_cmd_click_starts_from_the_cmd_clicked_line() {
        let mut selection = Selection::default();
        selection.select_one(Some(0));
        selection.toggle(3);
        selection.extend_to(5);
        assert_eq!(marked(&selection), [3, 4, 5]);
    }

    #[test]
    fn shift_arrows_grow_then_shrink_past_the_anchor() {
        let mut selection = Selection::default();
        selection.select_one(Some(2));
        selection.grow(true, 10);
        selection.grow(true, 10);
        assert_eq!(marked(&selection), [2, 3, 4]);
        selection.grow(false, 10);
        assert_eq!(marked(&selection), [2, 3]);
        selection.grow(false, 10);
        selection.grow(false, 10);
        assert_eq!(marked(&selection), [1, 2]);
    }

    #[test]
    fn shift_arrows_stop_at_the_ends_of_the_list() {
        let mut selection = Selection::default();
        selection.select_one(Some(1));
        selection.grow(true, 3);
        selection.grow(true, 3);
        assert_eq!(marked(&selection), [1, 2]);
        selection.select_one(Some(0));
        selection.grow(false, 3);
        assert_eq!(marked(&selection), [0]);
    }

    #[test]
    fn shift_arrows_with_nothing_selected_pick_the_first_line() {
        let mut selection = Selection::default();
        selection.grow(true, 3);
        assert_eq!(marked(&selection), [0]);
        let mut empty = Selection::default();
        empty.grow(true, 0);
        assert_eq!(empty.count(), 0);
    }

    #[test]
    fn select_all_takes_every_shown_line_and_keeps_the_head() {
        let mut selection = Selection::default();
        selection.select_one(Some(2));
        selection.select_all(4);
        assert_eq!(marked(&selection), [0, 1, 2, 3]);
        assert_eq!(selection.head(), Some(2));
    }

    #[test]
    fn esc_goes_back_to_the_head_line() {
        let mut selection = Selection::default();
        selection.select_one(Some(1));
        selection.extend_to(3);
        selection.collapse();
        assert_eq!(marked(&selection), [3]);
    }

    #[test]
    fn clear_selects_nothing() {
        let mut selection = Selection::default();
        selection.select_all(3);
        selection.clear();
        assert_eq!(selection.count(), 0);
        assert_eq!(selection.head(), None);
    }
}
