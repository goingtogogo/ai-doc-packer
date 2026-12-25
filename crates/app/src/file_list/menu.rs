//! The right-click menu on the list's lines. Each item runs one of the list's actions, so
//! a menu item and its key share one handler, and the menu shows the key next to it.

use std::path::PathBuf;

use gpui_kit::component::menu::PopupMenu;
use gpui_kit::{Action, ClipboardItem, Context};

use crate::file_list::{FileList, FileListEvent};
use crate::finder;
use crate::keymap::{
    AddToChat, CopyFiles, CopyPath, CutFiles, OpenInQuickLook, PasteFiles, RenameFile,
    RevealInFinder,
};
use crate::rows::Row;
use crate::tree::{Line, LineKind, Tree};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    AddToChat,
    QuickLook,
    Reveal,
    Copy,
    Cut,
    Paste,
    CopyPath,
    Rename,
}

impl Entry {
    fn label(self) -> &'static str {
        match self {
            Entry::AddToChat => "Add to Chat",
            Entry::QuickLook => "Open in Quick Look",
            Entry::Reveal => "Reveal in Finder",
            Entry::Copy => "Copy",
            Entry::Cut => "Cut",
            Entry::Paste => "Paste",
            Entry::CopyPath => "Copy Path",
            Entry::Rename => "Rename",
        }
    }

    fn action(self) -> Box<dyn Action> {
        match self {
            Entry::AddToChat => Box::new(AddToChat),
            Entry::QuickLook => Box::new(OpenInQuickLook),
            Entry::Reveal => Box::new(RevealInFinder),
            Entry::Copy => Box::new(CopyFiles),
            Entry::Cut => Box::new(CutFiles),
            Entry::Paste => Box::new(PasteFiles),
            Entry::CopyPath => Box::new(CopyPath),
            Entry::Rename => Box::new(RenameFile),
        }
    }

    /// A line goes above these, as in Finder's menu.
    fn starts_group(self) -> bool {
        matches!(self, Entry::QuickLook | Entry::Copy | Entry::Rename)
    }
}

/// What the right-clicked lines hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MenuTarget {
    pub files: usize,
    pub folders: usize,
    /// The line the keyboard is on (the clicked one) is a file, so Quick Look has one to show.
    pub head_is_file: bool,
    /// ⌘C or ⌘X picked something to paste.
    pub can_paste: bool,
}

/// Every item, always in the same order; the ones that can't act on `target` are greyed.
/// Only files are copied, moved, renamed or sent to the chat (folders are skipped by core).
pub fn menu_items(target: &MenuTarget) -> Vec<(Entry, bool)> {
    let any_file = target.files > 0;
    let one_file = target.files == 1 && target.folders == 0;
    vec![
        (Entry::AddToChat, any_file),
        (Entry::QuickLook, target.head_is_file),
        (Entry::Reveal, true),
        (Entry::Copy, any_file),
        (Entry::Cut, any_file),
        (Entry::Paste, target.can_paste),
        (Entry::CopyPath, true),
        (Entry::Rename, one_file),
    ]
}

impl FileList {
    /// Builds the menu for a right-click on line `ix`, selecting that line first unless it
    /// is already part of the selection.
    pub(super) fn context_menu(
        &mut self,
        ix: usize,
        menu: PopupMenu,
        cx: &mut Context<Self>,
    ) -> PopupMenu {
        self.selection.point_at(ix);
        cx.notify();
        let mut menu = menu.action_context(self.focus.clone());
        for (entry, enabled) in menu_items(&self.menu_target()) {
            if entry.starts_group() {
                menu = menu.separator();
            }
            menu = menu.menu_with_disabled(entry.label(), entry.action(), !enabled);
        }
        menu
    }

    fn menu_target(&self) -> MenuTarget {
        let picked = self.picked_lines();
        let files = picked
            .iter()
            .filter(|&&ix| matches!(self.lines[ix].kind, LineKind::File(_)))
            .count();
        let head_is_file = self
            .selection
            .head()
            .and_then(|ix| self.lines.get(ix))
            .is_some_and(|line| matches!(line.kind, LineKind::File(_)));
        MenuTarget {
            files,
            folders: picked.len() - files,
            head_is_file,
            can_paste: self.clipboard.is_some(),
        }
    }

    /// The selected lines, in list order.
    pub(super) fn picked_lines(&self) -> Vec<usize> {
        (0..self.lines.len())
            .filter(|&ix| self.selection.contains(ix))
            .collect()
    }

    fn picked_paths(&self) -> Vec<PathBuf> {
        paths_on(&self.tree, &self.lines, &self.rows, &self.picked_lines())
    }

    /// ⌥⌘R: one Finder window with the selected files and folders selected.
    pub(super) fn reveal_selection(&self) {
        finder::reveal(&self.picked_paths());
    }

    /// ⌥⌘C: the full paths as text, for a terminal or an email.
    pub(super) fn copy_paths(&self, cx: &mut Context<Self>) {
        let paths = self.picked_paths();
        if !paths.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(finder::path_text(&paths)));
        }
    }

    /// Hands the selected files to the chat's input; the user still writes and sends it.
    pub(super) fn add_to_chat(&self, cx: &mut Context<Self>) {
        let files = self.selected_files();
        if !files.is_empty() {
            cx.emit(FileListEvent::AddToChat(files));
        }
    }
}

/// The files and folders on lines `picked`, in list order.
fn paths_on(tree: &Tree, lines: &[Line], rows: &[Row], picked: &[usize]) -> Vec<PathBuf> {
    picked
        .iter()
        .filter_map(|&ix| match lines.get(ix)?.kind {
            LineKind::File(row) => rows.get(row).map(|row| row.path.clone()),
            LineKind::Folder { folder, .. } => Some(tree.folder_path(folder).to_path_buf()),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::OpenFolders;
    use doc_packer_core::index::IndexedFile;

    fn enabled(target: MenuTarget) -> Vec<Entry> {
        menu_items(&target)
            .into_iter()
            .filter(|(_, enabled)| *enabled)
            .map(|(entry, _)| entry)
            .collect()
    }

    const ONE_FILE: MenuTarget = MenuTarget {
        files: 1,
        folders: 0,
        head_is_file: true,
        can_paste: false,
    };

    #[test]
    fn every_menu_lists_the_same_items_in_the_same_order() {
        let entries: Vec<Entry> = menu_items(&ONE_FILE).into_iter().map(|(e, _)| e).collect();
        assert_eq!(
            entries,
            [
                Entry::AddToChat,
                Entry::QuickLook,
                Entry::Reveal,
                Entry::Copy,
                Entry::Cut,
                Entry::Paste,
                Entry::CopyPath,
                Entry::Rename,
            ]
        );
    }

    #[test]
    fn a_file_can_do_everything_but_paste_until_something_is_copied() {
        assert_eq!(
            enabled(ONE_FILE),
            [
                Entry::AddToChat,
                Entry::QuickLook,
                Entry::Reveal,
                Entry::Copy,
                Entry::Cut,
                Entry::CopyPath,
                Entry::Rename,
            ]
        );
        let copied = MenuTarget {
            can_paste: true,
            ..ONE_FILE
        };
        assert!(enabled(copied).contains(&Entry::Paste));
    }

    #[test]
    fn a_folder_can_be_revealed_pasted_into_and_its_path_copied() {
        let folder = MenuTarget {
            files: 0,
            folders: 1,
            head_is_file: false,
            can_paste: true,
        };
        assert_eq!(
            enabled(folder),
            [Entry::Reveal, Entry::Paste, Entry::CopyPath]
        );
    }

    #[test]
    fn several_files_can_do_everything_but_rename() {
        let several = MenuTarget {
            files: 3,
            folders: 1,
            head_is_file: true,
            can_paste: false,
        };
        let items = enabled(several);
        assert!(!items.contains(&Entry::Rename), "{items:?}");
        for entry in [
            Entry::AddToChat,
            Entry::QuickLook,
            Entry::Reveal,
            Entry::Copy,
            Entry::Cut,
            Entry::CopyPath,
        ] {
            assert!(items.contains(&entry), "{entry:?} in {items:?}");
        }
    }

    #[test]
    fn reveal_and_copy_path_take_folders_as_well_as_files() {
        let file = IndexedFile {
            path: "/docs/visa/evisa.pdf".into(),
            size: 1_000,
            mtime: std::time::SystemTime::UNIX_EPOCH,
            hash: "0".repeat(64),
        };
        let rows = vec![crate::rows::make_row(&file, None, None)];
        let tree = Tree::build(&["/docs".into()], &rows, None);
        let mut open = OpenFolders::default();
        open.set(std::path::Path::new("/docs/visa"), true);
        let lines = tree.flatten(&open, None);
        let all: Vec<usize> = (0..lines.len()).collect();

        assert_eq!(
            paths_on(&tree, &lines, &rows, &all),
            [
                PathBuf::from("/docs"),
                PathBuf::from("/docs/visa"),
                PathBuf::from("/docs/visa/evisa.pdf"),
            ]
        );
    }
}
