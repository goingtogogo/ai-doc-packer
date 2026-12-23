//! The file list as a folder tree. The screen draws a flat list of lines (`flatten`), so
//! the list stays virtualised however many files there are.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use doc_packer_core::types::DocType;

use crate::rows::{Row, short_folder, type_heading};

/// One folder in the tree.
#[derive(Debug)]
struct Folder {
    path: PathBuf,
    /// The last part of the path. The full path of an added folder is in Settings.
    name: String,
    /// Indexes into `Tree::folders`, sorted by name.
    folders: Vec<usize>,
    /// Indexes into the rows, sorted by name.
    files: Vec<usize>,
}

/// Every indexed file arranged under the folders the user added.
#[derive(Debug, Default)]
pub struct Tree {
    folders: Vec<Folder>,
    /// Indexes into `folders`, in the order the folders were added.
    roots: Vec<usize>,
}

/// What a line in the list is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    /// An index into the tree's folders; use `Tree::folder_name` and `Tree::folder_path`.
    Folder { folder: usize, open: bool },
    /// The heading of one document type's files, in the Types view; `None` heads the
    /// unlabelled ones.
    Type {
        doc_type: Option<DocType>,
        count: usize,
        open: bool,
    },
    /// An index into the rows.
    File(usize),
}

impl LineKind {
    /// Whether a folder or type heading is open; `None` for a file.
    pub fn is_open(self) -> Option<bool> {
        match self {
            LineKind::Folder { open, .. } | LineKind::Type { open, .. } => Some(open),
            LineKind::File(_) => None,
        }
    }
}

/// What a line shows. Line numbers change when the list is rebuilt; this does not, so a
/// selection can be found again.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LineKey {
    /// A folder or a file.
    Path(PathBuf),
    /// A type heading.
    Type(Option<DocType>),
}

/// One line on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line {
    /// 0 for a root; each level inside adds one, for the indent.
    pub depth: usize,
    pub kind: LineKind,
    /// The line of the folder this line sits in, so Left can jump to it.
    pub parent: Option<usize>,
}

/// Which folders are open. Lives as long as the window, so a folder stays as the user left
/// it when the list is read again (spec: "persists for the session").
#[derive(Debug, Default)]
pub struct OpenFolders {
    /// Only folders the user toggled. The rest use the default: roots open, others shut,
    /// so a new folder shows its top level and not every file at once.
    toggled: HashMap<PathBuf, bool>,
}

impl OpenFolders {
    pub fn is_open(&self, path: &Path, is_root: bool) -> bool {
        self.toggled.get(path).copied().unwrap_or(is_root)
    }

    pub fn set(&mut self, path: &Path, open: bool) {
        self.toggled.insert(path.to_path_buf(), open);
    }
}

/// What Left or Right does on the selected line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyMove {
    /// Open or shut the folder on this line.
    Toggle(usize),
    /// Select this line instead.
    Select(usize),
    Nothing,
}

impl Tree {
    /// Builds the tree. A file under no added folder gets its own folder as a root, so it is
    /// never hidden.
    pub fn build(roots: &[PathBuf], rows: &[Row], home: Option<&Path>) -> Tree {
        let mut tree = Tree::default();
        // Path -> index into `folders`, so each folder is made once.
        let mut by_path: HashMap<PathBuf, usize> = HashMap::new();
        for root in roots {
            tree.add_root(root, home, &mut by_path);
        }

        for (row_ix, row) in rows.iter().enumerate() {
            let Some(parent) = row.path.parent() else {
                continue;
            };
            // Added folders never nest (adding an outer one replaces the inner one), so
            // at most one root holds the file.
            let root = roots
                .iter()
                .find(|root| parent.starts_with(root))
                .cloned()
                .unwrap_or_else(|| parent.to_path_buf());
            let mut current = tree.add_root(&root, home, &mut by_path);
            // Walk down from the root, making each inner folder on the way.
            let rest = parent.strip_prefix(&root).unwrap_or(Path::new(""));
            let mut path = root.clone();
            for part in rest.components() {
                path.push(part);
                current = match by_path.get(&path) {
                    Some(&ix) => ix,
                    None => {
                        let ix = tree.folders.len();
                        tree.folders.push(Folder {
                            path: path.clone(),
                            name: part.as_os_str().to_string_lossy().into_owned(),
                            folders: Vec::new(),
                            files: Vec::new(),
                        });
                        tree.folders[current].folders.push(ix);
                        by_path.insert(path.clone(), ix);
                        ix
                    }
                };
            }
            tree.folders[current].files.push(row_ix);
        }

        tree.tell_roots_apart(home);

        // Sort once here, so drawing never sorts. Folders and files are kept apart, and
        // folders are listed first.
        let names: Vec<String> = tree.folders.iter().map(|f| f.name.clone()).collect();
        for folder in &mut tree.folders {
            folder
                .folders
                .sort_by(|&a, &b| by_name(&names[a], &names[b]));
            folder
                .files
                .sort_by(|&a, &b| by_name(&rows[a].name, &rows[b].name));
        }
        tree
    }

    /// Two added folders with the same last name ("Documents" on two disks) show their
    /// short paths instead, so they can be told apart. Unique names stay short.
    fn tell_roots_apart(&mut self, home: Option<&Path>) {
        let names: Vec<String> = self
            .roots
            .iter()
            .map(|&root| self.folders[root].name.clone())
            .collect();
        for (ix, &root) in self.roots.iter().enumerate() {
            let clashes = names.iter().filter(|name| **name == names[ix]).count() > 1;
            if clashes {
                let folder = &mut self.folders[root];
                folder.name = short_folder(&folder.path, home);
            }
        }
    }

    /// Returns the root folder for `path`, making it if it is new.
    fn add_root(
        &mut self,
        path: &Path,
        home: Option<&Path>,
        by_path: &mut HashMap<PathBuf, usize>,
    ) -> usize {
        if let Some(&ix) = by_path.get(path) {
            return ix;
        }
        let ix = self.folders.len();
        self.folders.push(Folder {
            path: path.to_path_buf(),
            name: last_part(path, home),
            folders: Vec::new(),
            files: Vec::new(),
        });
        self.roots.push(ix);
        by_path.insert(path.to_path_buf(), ix);
        ix
    }

    pub fn folder_name(&self, folder: usize) -> &str {
        &self.folders[folder].name
    }

    pub fn folder_path(&self, folder: usize) -> &Path {
        &self.folders[folder].path
    }

    pub fn is_root(&self, folder: usize) -> bool {
        self.roots.contains(&folder)
    }

    /// The lines to show. While filtering, only matching files show, with their folders open;
    /// the open/shut state is kept for later.
    pub fn flatten(&self, open: &OpenFolders, matches: Option<&[bool]>) -> Vec<Line> {
        // With a filter, work out once which folders hold a match anywhere below them.
        let has_match = matches.map(|m| self.folders_with_matches(m));
        let mut lines = Vec::new();
        for &root in &self.roots {
            self.push_folder(root, 0, None, open, matches, has_match.as_ref(), &mut lines);
        }
        lines
    }

    #[allow(clippy::too_many_arguments)] // plain recursion; a struct would only hide it
    fn push_folder(
        &self,
        folder: usize,
        depth: usize,
        parent: Option<usize>,
        open: &OpenFolders,
        matches: Option<&[bool]>,
        has_match: Option<&Vec<bool>>,
        lines: &mut Vec<Line>,
    ) {
        if let Some(has_match) = has_match
            && !has_match[folder]
        {
            return;
        }
        let node = &self.folders[folder];
        let is_open = match matches {
            Some(_) => true,
            None => open.is_open(&node.path, self.is_root(folder)),
        };
        let here = lines.len();
        lines.push(Line {
            depth,
            kind: LineKind::Folder {
                folder,
                open: is_open,
            },
            parent,
        });
        if !is_open {
            return;
        }
        for &child in &node.folders {
            self.push_folder(
                child,
                depth + 1,
                Some(here),
                open,
                matches,
                has_match,
                lines,
            );
        }
        for &row in &node.files {
            if matches.is_some_and(|m| !m[row]) {
                continue;
            }
            lines.push(Line {
                depth: depth + 1,
                kind: LineKind::File(row),
                parent: Some(here),
            });
        }
    }

    /// One flag per folder: does it hold a matching file anywhere below it?
    fn folders_with_matches(&self, matches: &[bool]) -> Vec<bool> {
        let mut result = vec![false; self.folders.len()];
        for &root in &self.roots {
            self.mark_matches(root, matches, &mut result);
        }
        result
    }

    fn mark_matches(&self, folder: usize, matches: &[bool], result: &mut [bool]) -> bool {
        let node = &self.folders[folder];
        let mut any = node.files.iter().any(|&row| matches[row]);
        for &child in &node.folders {
            // No short-circuit: every child folder needs its own flag.
            if self.mark_matches(child, matches, result) {
                any = true;
            }
        }
        result[folder] = any;
        any
    }
}

/// "Documents" for `~/Documents`. The home folder itself is `~`, and a path with no last
/// part (`/`) is shown whole.
fn last_part(path: &Path, home: Option<&Path>) -> String {
    match path.file_name() {
        Some(last) if Some(path) != home => last.to_string_lossy().into_owned(),
        _ => short_folder(path, home),
    }
}

/// Name order as a person expects it: ignoring case first, then exact, so the order is
/// stable when two names differ only by case.
fn by_name(a: &str, b: &str) -> Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| a.cmp(b))
}

/// The folder or file a line shows; none for a type heading.
pub fn line_path<'a>(tree: &'a Tree, rows: &'a [Row], line: &Line) -> Option<&'a Path> {
    match line.kind {
        LineKind::Folder { folder, .. } => Some(tree.folder_path(folder)),
        LineKind::File(row) => rows.get(row).map(|row| row.path.as_path()),
        LineKind::Type { .. } => None,
    }
}

pub fn line_key(tree: &Tree, rows: &[Row], line: &Line) -> Option<LineKey> {
    match line.kind {
        LineKind::Type { doc_type, .. } => Some(LineKey::Type(doc_type)),
        _ => line_path(tree, rows, line).map(|path| LineKey::Path(path.to_path_buf())),
    }
}

/// The folders above the selected line, outermost first, for the top bar. A selected
/// folder includes itself. In the Types view it is the type's name.
pub fn breadcrumb(tree: &Tree, lines: &[Line], selected: Option<usize>) -> Vec<String> {
    let Some(mut ix) = selected.filter(|&ix| ix < lines.len()) else {
        return Vec::new();
    };
    if matches!(lines[ix].kind, LineKind::File(_)) {
        match lines[ix].parent {
            Some(parent) => ix = parent,
            None => return Vec::new(),
        }
    }
    let mut names = Vec::new();
    loop {
        match lines[ix].kind {
            LineKind::Folder { folder, .. } => names.push(tree.folder_name(folder).to_string()),
            LineKind::Type { doc_type, .. } => names.push(type_heading(doc_type)),
            LineKind::File(_) => {}
        }
        match lines[ix].parent {
            Some(parent) => ix = parent,
            None => break,
        }
    }
    names.reverse();
    names
}

/// Right: open a shut folder; on an open one, step to its first child.
pub fn key_right(lines: &[Line], selected: Option<usize>) -> KeyMove {
    let Some(ix) = selected.filter(|&ix| ix < lines.len()) else {
        return KeyMove::Nothing;
    };
    match lines[ix].kind.is_open() {
        Some(false) => KeyMove::Toggle(ix),
        Some(true) => match lines.get(ix + 1) {
            Some(next) if next.parent == Some(ix) => KeyMove::Select(ix + 1),
            _ => KeyMove::Nothing,
        },
        None => KeyMove::Nothing,
    }
}

/// Left: shut an open folder; otherwise step up to the folder this line sits in.
pub fn key_left(lines: &[Line], selected: Option<usize>) -> KeyMove {
    let Some(ix) = selected.filter(|&ix| ix < lines.len()) else {
        return KeyMove::Nothing;
    };
    match (lines[ix].kind.is_open(), lines[ix].parent) {
        (Some(true), _) => KeyMove::Toggle(ix),
        (_, Some(parent)) => KeyMove::Select(parent),
        (_, None) => KeyMove::Nothing,
    }
}

/// The guide lines drawn before one list line, from its parent folder down to it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Guides {
    /// One flag per level above the line's own: whether that level's line passes by
    /// here on its way to a later child.
    pub through: Vec<bool>,
    /// The line is its folder's last child, so the guide turns into it and stops.
    pub last: bool,
}

/// Guides for every line. Walks back from the end, remembering at each depth whether a
/// later line of that depth comes before the folder ends.
pub fn guides(lines: &[Line]) -> Vec<Guides> {
    let mut later_at_depth: Vec<bool> = Vec::new();
    let mut out = vec![Guides::default(); lines.len()];
    for (ix, line) in lines.iter().enumerate().rev() {
        let depth = line.depth;
        if later_at_depth.len() <= depth {
            later_at_depth.resize(depth + 1, false);
        }
        if depth > 0 {
            out[ix] = Guides {
                through: (1..depth).map(|level| later_at_depth[level]).collect(),
                last: !later_at_depth[depth],
            };
        }
        later_at_depth[depth] = true;
        // Deeper lines further down belong to another folder.
        later_at_depth.truncate(depth + 1);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rows::{filter_rows, make_row};
    use doc_packer_core::index::IndexedFile;
    use std::time::SystemTime;

    fn rows(paths: &[&str]) -> Vec<Row> {
        paths
            .iter()
            .map(|p| {
                let file = IndexedFile {
                    path: PathBuf::from(p),
                    size: 1,
                    mtime: SystemTime::UNIX_EPOCH,
                    hash: "0".repeat(64),
                };
                make_row(&file, None, None)
            })
            .collect()
    }

    /// Each line as indent + name, with "/" after a folder, so a test reads like the screen.
    fn shown(tree: &Tree, rows: &[Row], lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|line| {
                let indent = "  ".repeat(line.depth);
                match line.kind {
                    LineKind::Folder { folder, .. } => {
                        format!("{indent}{}/", tree.folder_name(folder))
                    }
                    LineKind::File(row) => format!("{indent}{}", rows[row].name),
                    LineKind::Type { .. } => panic!("no types in this view"),
                }
            })
            .collect()
    }

    fn matches(rows: &[Row], query: &str) -> Vec<bool> {
        let mut flags = vec![false; rows.len()];
        for ix in filter_rows(rows, query) {
            flags[ix] = true;
        }
        flags
    }

    fn open_all(tree: &Tree) -> OpenFolders {
        let mut open = OpenFolders::default();
        for folder in &tree.folders {
            open.set(&folder.path, true);
        }
        open
    }

    #[test]
    fn files_nest_under_their_folders_with_folders_first_then_by_name() {
        let rows = rows(&[
            "/docs/zeta.pdf",
            "/docs/Bank/b.pdf",
            "/docs/alpha.pdf",
            "/docs/bank2/x.pdf",
            "/docs/Bank/a.pdf",
            "/docs/Bank/2024/old.pdf",
        ]);
        let tree = Tree::build(&[PathBuf::from("/docs")], &rows, None);
        let lines = tree.flatten(&open_all(&tree), None);
        assert_eq!(
            shown(&tree, &rows, &lines),
            vec![
                "docs/",
                "  Bank/",
                "    2024/",
                "      old.pdf",
                "    a.pdf",
                "    b.pdf",
                "  bank2/",
                "    x.pdf",
                "  alpha.pdf",
                "  zeta.pdf",
            ]
        );
        // Each line knows the folder line it sits in.
        assert_eq!(lines[0].parent, None);
        assert_eq!(lines[3].parent, Some(2));
        assert_eq!(lines[4].parent, Some(1));
    }

    #[test]
    fn each_added_folder_is_a_root_in_the_order_added() {
        let rows = rows(&["/b/one.pdf", "/a/two.pdf", "/Users/alex/Docs/three.pdf"]);
        let roots = [
            PathBuf::from("/b"),
            PathBuf::from("/a"),
            PathBuf::from("/Users/alex/Docs"),
        ];
        let home = Path::new("/Users/alex");
        let tree = Tree::build(&roots, &rows, Some(home));
        let lines = tree.flatten(&OpenFolders::default(), None);
        assert_eq!(
            shown(&tree, &rows, &lines),
            vec!["b/", "  one.pdf", "a/", "  two.pdf", "Docs/", "  three.pdf"]
        );
    }

    #[test]
    fn an_added_folder_with_no_files_still_shows() {
        let tree = Tree::build(&[PathBuf::from("/empty")], &[], None);
        let lines = tree.flatten(&OpenFolders::default(), None);
        assert_eq!(shown(&tree, &[], &lines), vec!["empty/"]);
    }

    #[test]
    fn a_file_outside_every_added_folder_still_shows() {
        let rows = rows(&["/stray/x.pdf"]);
        let tree = Tree::build(&[PathBuf::from("/docs")], &rows, None);
        let lines = tree.flatten(&OpenFolders::default(), None);
        assert_eq!(
            shown(&tree, &rows, &lines),
            vec!["docs/", "stray/", "  x.pdf"]
        );
    }

    #[test]
    fn roots_start_open_and_inner_folders_shut() {
        let rows = rows(&["/docs/inner/a.pdf", "/docs/b.pdf"]);
        let tree = Tree::build(&[PathBuf::from("/docs")], &rows, None);
        let mut open = OpenFolders::default();
        let lines = tree.flatten(&open, None);
        assert_eq!(
            shown(&tree, &rows, &lines),
            vec!["docs/", "  inner/", "  b.pdf"]
        );

        // Opening the inner folder shows its file; shutting the root hides everything.
        open.set(Path::new("/docs/inner"), true);
        let lines = tree.flatten(&open, None);
        assert_eq!(lines.len(), 4);
        assert_eq!(
            lines[1].kind,
            LineKind::Folder {
                folder: 1,
                open: true
            }
        );
        open.set(Path::new("/docs"), false);
        let lines = tree.flatten(&open, None);
        assert_eq!(shown(&tree, &rows, &lines), vec!["docs/"]);
    }

    #[test]
    fn open_state_survives_a_rebuild() {
        let first = rows(&["/docs/inner/a.pdf"]);
        let roots = [PathBuf::from("/docs")];
        let mut open = OpenFolders::default();
        open.set(Path::new("/docs/inner"), true);
        Tree::build(&roots, &first, None);

        // The list is read again (an index run finished) with a new file in it.
        let second = rows(&["/docs/inner/a.pdf", "/docs/inner/b.pdf"]);
        let tree = Tree::build(&roots, &second, None);
        let lines = tree.flatten(&open, None);
        assert_eq!(
            shown(&tree, &second, &lines),
            vec!["docs/", "  inner/", "    a.pdf", "    b.pdf"]
        );
    }

    #[test]
    fn filter_shows_matches_with_their_folders_open() {
        let rows = rows(&[
            "/docs/rent/deep/lease.pdf",
            "/docs/rent/notes.pdf",
            "/docs/bank/statement.pdf",
            "/other/lease-copy.pdf",
        ]);
        let roots = [PathBuf::from("/docs"), PathBuf::from("/other")];
        let tree = Tree::build(&roots, &rows, None);
        // Everything shut by hand: the filter still opens the way to each match.
        let mut open = OpenFolders::default();
        open.set(Path::new("/docs"), false);
        open.set(Path::new("/other"), false);

        let flags = matches(&rows, "lease");
        let lines = tree.flatten(&open, Some(&flags));
        assert_eq!(
            shown(&tree, &rows, &lines),
            vec![
                "docs/",
                "  rent/",
                "    deep/",
                "      lease.pdf",
                "other/",
                "  lease-copy.pdf",
            ]
        );

        // No match anywhere: nothing shows. Clearing the filter brings back the shut state.
        let flags = matches(&rows, "nothing-like-this");
        assert!(tree.flatten(&open, Some(&flags)).is_empty());
        let lines = tree.flatten(&open, None);
        assert_eq!(shown(&tree, &rows, &lines), vec!["docs/", "other/"]);
    }

    #[test]
    fn right_opens_then_steps_in_and_left_shuts_then_steps_out() {
        let rows = rows(&["/docs/inner/a.pdf"]);
        let tree = Tree::build(&[PathBuf::from("/docs")], &rows, None);
        let mut open = OpenFolders::default();
        let lines = tree.flatten(&open, None); // /docs/, inner/

        // Right on a shut folder opens it.
        assert_eq!(key_right(&lines, Some(1)), KeyMove::Toggle(1));
        open.set(Path::new("/docs/inner"), true);
        let lines = tree.flatten(&open, None); // /docs/, inner/, a.pdf

        // Right on an open folder steps to its first child; on a file it does nothing.
        assert_eq!(key_right(&lines, Some(1)), KeyMove::Select(2));
        assert_eq!(key_right(&lines, Some(2)), KeyMove::Nothing);

        // Left on a file steps to its folder; on an open folder it shuts it.
        assert_eq!(key_left(&lines, Some(2)), KeyMove::Select(1));
        assert_eq!(key_left(&lines, Some(1)), KeyMove::Toggle(1));

        // Left on a shut inner folder steps out; on a shut root there is nowhere to go.
        open.set(Path::new("/docs/inner"), false);
        let lines = tree.flatten(&open, None);
        assert_eq!(key_left(&lines, Some(1)), KeyMove::Select(0));
        open.set(Path::new("/docs"), false);
        let lines = tree.flatten(&open, None);
        assert_eq!(key_left(&lines, Some(0)), KeyMove::Nothing);

        // No selection, or a stale one, does nothing.
        assert_eq!(key_left(&lines, None), KeyMove::Nothing);
        assert_eq!(key_right(&lines, Some(9)), KeyMove::Nothing);
    }

    #[test]
    fn an_open_empty_folder_has_nothing_to_step_into() {
        let tree = Tree::build(&[PathBuf::from("/empty")], &[], None);
        let lines = tree.flatten(&OpenFolders::default(), None);
        assert_eq!(key_right(&lines, Some(0)), KeyMove::Nothing);
    }

    #[test]
    fn the_breadcrumb_lists_the_folders_above_the_selection() {
        let rows = rows(&["/home/me/docs/payslips/a.pdf", "/home/me/docs/b.pdf"]);
        let tree = Tree::build(&[PathBuf::from("/home/me/docs")], &rows, None);
        let lines = tree.flatten(&open_all(&tree), None); // docs/, payslips/, a.pdf, b.pdf

        // A file shows its folders; a folder shows itself too; a root shows its last part.
        assert_eq!(breadcrumb(&tree, &lines, Some(2)), ["docs", "payslips"]);
        assert_eq!(breadcrumb(&tree, &lines, Some(1)), ["docs", "payslips"]);
        assert_eq!(breadcrumb(&tree, &lines, Some(3)), ["docs"]);
        assert_eq!(breadcrumb(&tree, &lines, Some(0)), ["docs"]);
    }

    #[test]
    fn no_selection_gives_an_empty_breadcrumb() {
        let rows = rows(&["/docs/a.pdf"]);
        let tree = Tree::build(&[PathBuf::from("/docs")], &rows, None);
        let lines = tree.flatten(&open_all(&tree), None);
        assert!(breadcrumb(&tree, &lines, None).is_empty());
        assert!(breadcrumb(&tree, &lines, Some(9)).is_empty());
    }

    #[test]
    fn added_folders_with_the_same_name_show_their_paths() {
        let home = Path::new("/home/me");
        let roots = [
            PathBuf::from("/home/me/Documents"),
            PathBuf::from("/Volumes/Backup/Documents"),
            PathBuf::from("/home/me/visa"),
        ];
        let tree = Tree::build(&roots, &[], Some(home));
        let lines = tree.flatten(&OpenFolders::default(), None);
        assert_eq!(
            shown(&tree, &[], &lines),
            ["~/Documents/", "/Volumes/Backup/Documents/", "visa/"]
        );
    }

    #[test]
    fn a_folder_with_no_last_part_is_shown_whole() {
        let home = Path::new("/home/me");
        assert_eq!(last_part(Path::new("/"), Some(home)), "/");
        assert_eq!(last_part(home, Some(home)), "~");
        assert_eq!(last_part(Path::new("/home/me/visa"), Some(home)), "visa");
    }

    fn line(depth: usize) -> Line {
        Line {
            depth,
            kind: LineKind::File(0),
            parent: None,
        }
    }

    #[test]
    fn guides_run_down_to_the_last_child_and_pass_by_deeper_ones() {
        // root / a / (a1, a2) / b
        let lines = [line(0), line(1), line(2), line(2), line(1)];
        let got = guides(&lines);
        assert_eq!(got[0], Guides::default());
        assert_eq!(
            got[1],
            Guides {
                through: vec![],
                last: false
            }
        );
        assert_eq!(
            got[2],
            Guides {
                through: vec![true],
                last: false
            }
        );
        assert_eq!(
            got[3],
            Guides {
                through: vec![true],
                last: true
            }
        );
        assert_eq!(
            got[4],
            Guides {
                through: vec![],
                last: true
            }
        );
    }

    #[test]
    fn a_guide_stops_after_the_last_child_even_when_a_later_folder_has_children() {
        // root / a / a1 ; root2 / b
        let lines = [line(0), line(1), line(2), line(0), line(1)];
        let got = guides(&lines);
        assert!(got[1].last);
        assert_eq!(
            got[2],
            Guides {
                through: vec![false],
                last: true
            }
        );
        assert!(got[4].last);
    }
}
