//! The file list grouped by document type instead of by folder. Uses only the labels
//! already in the index. Draws through the same flat lines as the folder tree.

use std::cmp::Reverse;
use std::collections::HashSet;

use doc_packer_core::types::DocType;

use crate::rows::Row;
use crate::tree::{Line, LineKind};

/// Every file with one label.
#[derive(Debug)]
struct TypeGroup {
    /// `None` holds the files with no label yet.
    doc_type: Option<DocType>,
    /// Indexes into the rows, last modified first.
    files: Vec<usize>,
}

#[derive(Debug, Default)]
pub struct TypeGroups {
    groups: Vec<TypeGroup>,
}

/// The groups the user shut; the rest are open. Kept for the session, like open folders.
pub type ShutTypes = HashSet<Option<DocType>>;

impl TypeGroups {
    /// Groups follow the type menu's order, with the unlabelled files last. A type with no
    /// files gets no group.
    pub fn build(rows: &[Row]) -> TypeGroups {
        let labels = DocType::ALL.into_iter().map(Some).chain([None]);
        let mut groups = Vec::new();
        for doc_type in labels {
            let mut files: Vec<usize> = (0..rows.len())
                .filter(|&ix| rows[ix].type_id == doc_type)
                .collect();
            files.sort_by_key(|&ix| (Reverse(rows[ix].mtime), rows[ix].name.to_lowercase()));
            if !files.is_empty() {
                groups.push(TypeGroup { doc_type, files });
            }
        }
        TypeGroups { groups }
    }

    /// The lines to show. While filtering, only groups with a match show, all open, and
    /// each count is the number of matches.
    pub fn flatten(&self, shut: &ShutTypes, matches: Option<&[bool]>) -> Vec<Line> {
        let mut lines = Vec::new();
        for group in &self.groups {
            let files: Vec<usize> = group
                .files
                .iter()
                .copied()
                .filter(|&row| matches.is_none_or(|flags| flags[row]))
                .collect();
            if files.is_empty() {
                continue;
            }
            let open = matches.is_some() || !shut.contains(&group.doc_type);
            let heading = lines.len();
            lines.push(Line {
                depth: 0,
                kind: LineKind::Type {
                    doc_type: group.doc_type,
                    count: files.len(),
                    open,
                },
                parent: None,
            });
            if open {
                lines.extend(files.into_iter().map(|row| Line {
                    depth: 1,
                    kind: LineKind::File(row),
                    parent: Some(heading),
                }));
            }
        }
        lines
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::rows::{make_row, type_heading};
    use crate::tree::{KeyMove, Tree, breadcrumb, key_left, key_right};
    use doc_packer_core::classify::Classification;
    use doc_packer_core::index::IndexedFile;
    use doc_packer_core::types::DocumentFields;
    use std::time::{Duration, SystemTime};

    /// A file last changed on day `day`, labelled `doc_type`.
    pub fn row(path: &str, doc_type: Option<DocType>, day: u64) -> Row {
        let file = IndexedFile {
            path: path.into(),
            size: 1,
            mtime: SystemTime::UNIX_EPOCH + Duration::from_secs(day * 86_400),
            hash: "0".repeat(64),
        };
        let label = doc_type.map(|doc_type| Classification {
            fields: DocumentFields {
                doc_type,
                confidence: 0.9,
                person_name: None,
                issue_date: None,
                expiry_date: None,
                period_start: None,
                period_end: None,
                issuer: None,
                evidence: None,
            },
            fallback_level: 3,
            model: "heuristic".into(),
            prompt_version: None,
            by_hand: false,
        });
        make_row(&file, label.as_ref(), None)
    }

    /// Each line as it reads on screen.
    fn shown(rows: &[Row], lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|line| match line.kind {
                LineKind::Type {
                    doc_type, count, ..
                } => format!("{} {count}", type_heading(doc_type)),
                LineKind::File(row) => format!("  {}", rows[row].name),
                LineKind::Folder { .. } => panic!("no folders in this view"),
            })
            .collect()
    }

    fn sample() -> Vec<Row> {
        vec![
            row("/d/scan.pdf", None, 9),
            row("/d/misc.pdf", Some(DocType::Other), 1),
            row("/d/may.pdf", Some(DocType::Payslip), 5),
            row("/d/work/june.pdf", Some(DocType::Payslip), 6),
            row("/d/passport.pdf", Some(DocType::Passport), 2),
        ]
    }

    #[test]
    fn files_group_by_type_newest_first_with_unlabelled_last() {
        let rows = sample();
        let lines = TypeGroups::build(&rows).flatten(&ShutTypes::new(), None);
        assert_eq!(
            shown(&rows, &lines),
            [
                "passport 1",
                "  passport.pdf",
                "payslip 2",
                "  june.pdf",
                "  may.pdf",
                "other 1",
                "  misc.pdf",
                "not labelled 1",
                "  scan.pdf",
            ]
        );
        assert_eq!(lines[3].parent, Some(2));
    }

    #[test]
    fn files_changed_at_the_same_time_go_by_name() {
        let rows = [row("/d/b.pdf", None, 1), row("/d/A.pdf", None, 1)];
        let lines = TypeGroups::build(&rows).flatten(&ShutTypes::new(), None);
        assert_eq!(
            shown(&rows, &lines),
            ["not labelled 2", "  A.pdf", "  b.pdf"]
        );
    }

    #[test]
    fn a_shut_group_keeps_its_count_and_a_filter_opens_it() {
        let rows = sample();
        let groups = TypeGroups::build(&rows);
        let shut = ShutTypes::from([Some(DocType::Payslip)]);
        let lines = groups.flatten(&shut, None);
        assert_eq!(shown(&rows, &lines)[2..4], ["payslip 2", "other 1"]);

        // Only june.pdf matches: the other groups go, and the count is of matches.
        let flags = [false, false, false, true, false];
        let lines = groups.flatten(&shut, Some(&flags));
        assert_eq!(shown(&rows, &lines), ["payslip 1", "  june.pdf"]);
    }

    #[test]
    fn left_and_right_work_on_groups_as_on_folders() {
        let rows = sample();
        let groups = TypeGroups::build(&rows);
        let lines = groups.flatten(&ShutTypes::new(), None);
        assert_eq!(key_right(&lines, Some(0)), KeyMove::Select(1));
        assert_eq!(key_left(&lines, Some(1)), KeyMove::Select(0));
        assert_eq!(key_left(&lines, Some(0)), KeyMove::Toggle(0));

        let lines = groups.flatten(&ShutTypes::from([Some(DocType::Passport)]), None);
        assert_eq!(key_right(&lines, Some(0)), KeyMove::Toggle(0));
    }

    #[test]
    fn the_breadcrumb_names_the_group() {
        let rows = sample();
        let lines = TypeGroups::build(&rows).flatten(&ShutTypes::new(), None);
        let tree = Tree::default();
        assert_eq!(breadcrumb(&tree, &lines, Some(3)), ["payslip"]);
        assert_eq!(breadcrumb(&tree, &lines, Some(7)), ["not labelled"]);
    }
}
