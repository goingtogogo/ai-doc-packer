//! The user's own file changes from the list (ADR 0009): ⌘C/⌘X/⌘V, Enter to rename, and
//! dragging files onto a folder, also from Finder. The list only says what was asked for;
//! the root checks the index is free and the library runs it.

use std::path::{Path, PathBuf};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Pixels, Point, Render,
    SharedString, Styled as _, Subscription, Window, div, px,
};

use gpui_kit::component::ActiveTheme as _;

use crate::file_list::FileList;
use crate::finder;
use crate::footer::{Cause, FooterMessage};
use crate::rows::Row;
use crate::theme::tokens;
use crate::tree::{Line, LineKind, Tree, line_path};
use doc_packer_core::index::file_name;

use crate::user_actions::{FileAction, count_text};

pub enum FileListEvent {
    /// A move, copy or rename the user asked for.
    Act(FileAction),
    /// Put these files into the chat's input.
    AddToChat(Vec<PathBuf>),
    /// A double-click: show the file in the preview column.
    OpenPreview,
}

/// What ⌘C or ⌘X picked, waiting for ⌘V. A copy also goes on the macOS pasteboard for
/// Finder and Mail; ⌘V in the list pastes only what was picked here.
pub struct Clipboard {
    files: Vec<PathBuf>,
    cut: bool,
}

/// The name being edited in place.
pub struct Renaming {
    pub path: PathBuf,
    pub input: Entity<InputState>,
    _subscription: Subscription,
}

/// What is carried while files are dragged.
#[derive(Clone)]
pub struct DraggedFiles {
    pub files: Vec<PathBuf>,
}

/// The label that follows the pointer while dragging.
pub struct DragLabel(SharedString);

impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(cx.theme().radius)
            .bg(cx.theme().secondary)
            .text_sm()
            .child(self.0.clone())
    }
}

impl DraggedFiles {
    pub fn label(&self) -> DragLabel {
        DragLabel(match self.files.as_slice() {
            [one] => file_name(one).into(),
            many => count_text(many.len()).into(),
        })
    }
}

impl FileList {
    /// The files among the selected lines; folders are left out (only files move for now).
    pub(super) fn selected_files(&self) -> Vec<PathBuf> {
        files_on(&self.lines, &self.rows, &self.picked_lines())
    }

    /// What dragging line `ix` carries: the whole selection if the line is in it, as in
    /// Finder, or just this file.
    pub(super) fn drag_payload(&self, ix: usize) -> Option<DraggedFiles> {
        let LineKind::File(row) = self.lines.get(ix)?.kind else {
            return None;
        };
        let files = if self.selection.contains(ix) {
            self.selected_files()
        } else {
            vec![self.rows[row].path.clone()]
        };
        Some(DraggedFiles { files })
    }

    /// ⌘C (`cut` false) or ⌘X.
    pub(super) fn copy_selection(&mut self, cut: bool, cx: &mut Context<Self>) {
        let files = self.selected_files();
        if files.is_empty() {
            return;
        }
        let message = picked_message(files.len(), cut);
        // Finder has no cut on the pasteboard: emptied, so Finder can't paste an older copy.
        if cut {
            finder::clear_pasteboard();
        } else {
            finder::put_on_pasteboard(&files);
        }
        self.clipboard = Some(Clipboard { files, cut });
        self.library.update(cx, |library, cx| {
            // How an action that still runs went must show too.
            if !library.is_acting() {
                library.file_action_starts(cx);
            }
            library.show(message, cx);
        });
    }

    /// ⌘V: into the selected folder, or the folder of the selected file.
    pub(super) fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(clipboard) = &self.clipboard else {
            return;
        };
        let Some(target) = folder_of(&self.tree, &self.lines, &self.rows, self.selection.head())
        else {
            return;
        };
        let files = clipboard.files.clone();
        let action = if clipboard.cut {
            // A cut is pasted once, as in Finder: the files are not at those paths any more.
            self.clipboard = None;
            FileAction::Move { files, target }
        } else {
            FileAction::Copy { files, target }
        };
        cx.emit(FileListEvent::Act(action));
    }

    /// Files dropped on line `ix`: moved into that folder, or into the folder of that file.
    pub(super) fn drop_on(&mut self, ix: usize, dragged: &DraggedFiles, cx: &mut Context<Self>) {
        let Some(target) = folder_of(&self.tree, &self.lines, &self.rows, Some(ix)) else {
            return;
        };
        // Dropped back where they came from: nothing to do, and nothing worth saying.
        if dragged
            .files
            .iter()
            .all(|file| file.parent() == Some(&target))
        {
            return;
        }
        cx.emit(FileListEvent::Act(FileAction::Move {
            files: dragged.files.clone(),
            target,
        }));
    }

    /// While the pointer is still, the marked folder must stay the same, even if the lines
    /// under it change.
    pub(super) fn drag_to(&mut self, position: Point<Pixels>) {
        self.drag_moved = self.drag_at.replace(position) != Some(position);
    }

    /// Files from Finder are over the list, not on a line: they would go into the selected
    /// line's folder, or the first one.
    pub(super) fn drag_over_list(&mut self, cx: &mut Context<Self>) {
        let folder = |ix| folder_of(&self.tree, &self.lines, &self.rows, ix);
        self.drop_target = folder(self.selection.head())
            // The first line is the first added folder, or the first one a search shows.
            .or_else(|| folder(Some(0)))
            .or_else(|| self.library.read(cx).settings().folders.first().cloned());
    }

    /// Files from Finder are over line `ix`.
    pub(super) fn drag_over_line(&mut self, ix: usize) {
        self.drop_target = folder_of(&self.tree, &self.lines, &self.rows, Some(ix));
    }

    /// Files from the list are dragged to `position`. A drop works only on a line, so nothing
    /// else gets a mark.
    pub(super) fn drag_inside_to(&mut self, position: Point<Pixels>) {
        let line = self.line_at(position);
        self.drop_target =
            line.and_then(|ix| folder_of(&self.tree, &self.lines, &self.rows, Some(ix)));
    }

    /// The line drawn at `position`. Worked out from the scroll, so it is right even when the
    /// list scrolls under a still pointer.
    fn line_at(&self, position: Point<Pixels>) -> Option<usize> {
        let layout = &tokens().layout;
        let list = self.scroll.0.borrow().base_handle.clone();
        let bounds = list.bounds();
        let side = px(layout.card_padding_x);
        let beside = position.x < bounds.left() + side || position.x >= bounds.right() - side;
        if beside || !bounds.contains(&position) {
            return None;
        }
        let first_line = bounds.top() + px(layout.card_padding_y) + list.offset().y;
        let ix = ((position.y - first_line) / px(layout.row_height)).floor();
        (ix >= 0.0 && ix < self.lines.len() as f32).then_some(ix as usize)
    }

    /// Whether line `ix` is the folder that gets the dragged files, or is in it. The folder's
    /// own line may be scrolled away.
    pub(super) fn is_in_drop_target(&self, ix: usize) -> bool {
        let line = self.lines.get(ix);
        let path = line.and_then(|line| line_path(&self.tree, &self.rows, line));
        match (path, &self.drop_target) {
            (Some(path), Some(target)) => path.starts_with(target),
            _ => false,
        }
    }

    /// Files from Finder dropped on the list: copied into the marked folder, so the originals
    /// stay in Finder.
    pub(super) fn drop_from_finder(&mut self, files: &[PathBuf], cx: &mut Context<Self>) {
        self.place_at_drop = Some(self.place(cx));
        let Some(target) = self.drop_target.take() else {
            // The first folder is added only once it has been read.
            if self.library.read(cx).is_indexing() {
                self.dropped_too_early = true;
                return cx.notify();
            }
            return self.library.update(cx, |library, cx| {
                let text = "Add a folder first (⌘O)";
                library.show(FooterMessage::problem(Cause::FolderList, text, text), cx)
            });
        };
        cx.emit(FileListEvent::Act(FileAction::CopyDropped {
            files: files.to_vec(),
            target,
        }));
    }

    /// Enter: edit the selected file's name in place.
    pub(super) fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.selection.head() else {
            return;
        };
        let Some(LineKind::File(row)) = self.lines.get(ix).map(|line| line.kind) else {
            return;
        };
        let path = self.rows[row].path.clone();
        let name = file_name(&path);
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        input.update(cx, |input, cx| input.focus(window, cx));
        let subscription = cx.subscribe_in(&input, window, Self::on_rename_event);
        self.renaming = Some(Renaming {
            path,
            input,
            _subscription: subscription,
        });
        cx.notify();
    }

    /// Enter saves; clicking away cancels, so no name changes by accident.
    fn on_rename_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::PressEnter { .. } => self.commit_rename(window, cx),
            InputEvent::Blur => self.cancel_rename(window, cx),
            _ => {}
        }
    }

    fn commit_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(renaming) = self.renaming.take() else {
            return;
        };
        let new_name = renaming.input.read(cx).value().trim().to_string();
        if new_name != file_name(&renaming.path) {
            cx.emit(FileListEvent::Act(FileAction::Rename {
                file: renaming.path,
                new_name,
            }));
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Esc while renaming, or a click away.
    pub(super) fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming.take().is_some() {
            self.focus.focus(window, cx);
            cx.notify();
        }
    }
}

/// After ⌘C or ⌘X. Nothing is copied or moved yet, so it doesn't say so.
fn picked_message(count: usize, cut: bool) -> FooterMessage {
    let files = count_text(count);
    let (short, verb, to) = match cut {
        true => ("move", "Cut", "move them"),
        false => ("paste", "Copied", "paste copies"),
    };
    FooterMessage::done(
        Cause::FileAction,
        format!("{files} ready to {short}"),
        format!("{verb} {files}; select a folder and press ⌘V to {to} here"),
    )
}

/// The files on lines `picked`, in list order; folder lines are skipped.
fn files_on(lines: &[Line], rows: &[Row], picked: &[usize]) -> Vec<PathBuf> {
    picked
        .iter()
        .filter_map(|&ix| match lines.get(ix)?.kind {
            LineKind::File(row) => rows.get(row).map(|row| row.path.clone()),
            LineKind::Folder { .. } => None,
        })
        .collect()
}

/// The folder a paste or drop on line `ix` goes into: the folder itself, or a file's folder.
fn folder_of(tree: &Tree, lines: &[Line], rows: &[Row], ix: Option<usize>) -> Option<PathBuf> {
    match lines.get(ix?)?.kind {
        LineKind::Folder { folder, .. } => Some(tree.folder_path(folder).to_path_buf()),
        LineKind::File(row) => rows.get(row)?.path.parent().map(Path::to_path_buf),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::OpenFolders;
    use doc_packer_core::index::IndexedFile;

    fn row(path: &str) -> Row {
        let file = IndexedFile {
            path: path.into(),
            size: 1_000,
            mtime: std::time::SystemTime::UNIX_EPOCH,
            hash: "0".repeat(64),
        };
        crate::rows::make_row(&file, None, None)
    }

    /// `/docs` holding `visa/` (shut) and `passport.pdf`, `lease.pdf`.
    fn list() -> (Tree, Vec<Line>, Vec<Row>) {
        let rows = vec![
            row("/docs/passport.pdf"),
            row("/docs/lease.pdf"),
            row("/docs/visa/evisa.pdf"),
        ];
        let tree = Tree::build(&["/docs".into()], &rows, None);
        let lines = tree.flatten(&OpenFolders::default(), None);
        (tree, lines, rows)
    }

    fn line_of(lines: &[Line], rows: &[Row], name: &str) -> usize {
        lines
            .iter()
            .position(|line| match line.kind {
                LineKind::File(row) => rows[row].name == name,
                LineKind::Folder { .. } => false,
            })
            .unwrap()
    }

    fn folder_line(tree: &Tree, lines: &[Line], path: &str) -> usize {
        lines
            .iter()
            .position(|line| match line.kind {
                LineKind::Folder { folder, .. } => tree.folder_path(folder) == Path::new(path),
                LineKind::File(_) => false,
            })
            .unwrap()
    }

    #[test]
    fn only_files_in_the_selection_are_picked() {
        let (tree, lines, rows) = list();
        let picked = [
            folder_line(&tree, &lines, "/docs"),
            folder_line(&tree, &lines, "/docs/visa"),
            line_of(&lines, &rows, "lease.pdf"),
        ];
        assert_eq!(
            files_on(&lines, &rows, &picked),
            vec![PathBuf::from("/docs/lease.pdf")]
        );
    }

    #[test]
    fn a_paste_or_drop_goes_into_a_folder_or_the_folder_of_a_file() {
        let (tree, lines, rows) = list();
        let visa = folder_line(&tree, &lines, "/docs/visa");
        let lease = line_of(&lines, &rows, "lease.pdf");

        assert_eq!(
            folder_of(&tree, &lines, &rows, Some(visa)),
            Some(PathBuf::from("/docs/visa"))
        );
        assert_eq!(
            folder_of(&tree, &lines, &rows, Some(lease)),
            Some(PathBuf::from("/docs"))
        );
        assert_eq!(folder_of(&tree, &lines, &rows, None), None);
    }

    #[test]
    fn copy_and_cut_say_how_many_files_are_ready() {
        for (count, cut, short) in [
            (1, false, "1 file ready to paste"),
            (1234, true, "1234 files ready to move"),
        ] {
            let message = picked_message(count, cut);
            assert_eq!(message.short, short);
            assert!(message.full.contains("press ⌘V to"));
            crate::footer::assert_short(&message);
        }
    }

    #[test]
    fn the_drag_label_names_one_file_or_counts_several() {
        let one = DraggedFiles {
            files: vec!["/docs/passport.pdf".into()],
        };
        assert_eq!(one.label().0.as_ref(), "passport.pdf");
        let two = DraggedFiles {
            files: vec!["/docs/a.pdf".into(), "/docs/b.pdf".into()],
        };
        assert_eq!(two.label().0.as_ref(), "2 files");
    }
}
