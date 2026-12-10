//! Adding and removing folders: what to index, and what to tell the user afterwards.
//!
//! Kept free of GPUI types so it can be unit-tested without opening a window. Every case
//! ends in a status line, so ⌘O never looks like it did nothing.

use std::path::{Path, PathBuf};

use crate::rows::Row;

/// How a chosen folder relates to the folders already added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderCheck {
    New,
    AlreadyAdded,
    /// Inside this added folder: its files are already indexed.
    Inside(PathBuf),
    /// Contains these added folders. It replaces them in the list: one entry covers the
    /// same files, and removing it later removes them all.
    Contains(Vec<PathBuf>),
}

/// Compares one canonical folder with the added ones. Paths compare by whole components,
/// so `/docs2` is not inside `/docs`.
pub fn check_folder(added: &[PathBuf], folder: &Path) -> FolderCheck {
    if added.iter().any(|existing| existing == folder) {
        return FolderCheck::AlreadyAdded;
    }
    if let Some(outer) = added.iter().find(|existing| folder.starts_with(existing)) {
        return FolderCheck::Inside(outer.clone());
    }
    let inner: Vec<PathBuf> = added
        .iter()
        .filter(|existing| existing.starts_with(folder))
        .cloned()
        .collect();
    if inner.is_empty() {
        FolderCheck::New
    } else {
        FolderCheck::Contains(inner)
    }
}

/// One folder that will be added by the next run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedFolder {
    pub folder: PathBuf,
    /// Added folders inside this one that it replaces in the list, named in the message.
    pub replaces: Vec<PathBuf>,
}

/// What ⌘O will do with the chosen folders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddPlan {
    /// Every folder to index: the new list, which is also what gets saved. Core drops rows
    /// outside the folders it is given, so the run always gets the whole list.
    pub folders: Vec<PathBuf>,
    pub added: Vec<AddedFolder>,
    /// One message per chosen folder that was skipped ("Already added: Taxes").
    pub skipped: Vec<String>,
}

/// Decides, for each chosen (canonical) folder, whether to add it or say why not.
pub fn plan_add(current: &[PathBuf], chosen: &[PathBuf]) -> AddPlan {
    let mut folders = current.to_vec();
    let mut added = Vec::new();
    let mut skipped = Vec::new();
    for folder in chosen {
        // Checked against the list so far, so picking a folder and its subfolder in one
        // dialog adds only the outer one.
        match check_folder(&folders, folder) {
            FolderCheck::AlreadyAdded => {
                skipped.push(format!("Already added: {}", folder_name(folder)));
            }
            FolderCheck::Inside(outer) => skipped.push(format!(
                "{} is inside {}, which is already added",
                folder_name(folder),
                folder_name(&outer)
            )),
            FolderCheck::New => {
                folders.push(folder.clone());
                added.push(AddedFolder {
                    folder: folder.clone(),
                    replaces: Vec::new(),
                });
            }
            FolderCheck::Contains(inner) => {
                // The outer folder takes the inner ones' place. A folder chosen earlier in
                // this same dialog is not "replaced" for the user: it was never added.
                folders.retain(|existing| !inner.contains(existing));
                added.retain(|item| !inner.contains(&item.folder));
                let replaces = inner
                    .into_iter()
                    .filter(|path| current.contains(path))
                    .collect();
                folders.push(folder.clone());
                added.push(AddedFolder {
                    folder: folder.clone(),
                    replaces,
                });
            }
        }
    }
    AddPlan {
        folders,
        added,
        skipped,
    }
}

/// The status after a run that added folders: how many documents each one holds.
pub fn added_message(added: &[AddedFolder], rows: &[Row]) -> Vec<String> {
    added
        .iter()
        .map(|item| {
            let name = folder_name(&item.folder);
            let count = rows
                .iter()
                .filter(|row| row.path.starts_with(&item.folder))
                .count();
            let text = match count {
                0 => format!("No documents found in {name}"),
                1 => format!("Added {name}: 1 document"),
                n => format!("Added {name}: {n} documents"),
            };
            if item.replaces.is_empty() {
                return text;
            }
            let inner: Vec<String> = item.replaces.iter().map(|p| folder_name(p)).collect();
            format!("{text} (replaces {}, which is inside it)", inner.join(", "))
        })
        .collect()
}

/// The folder list without `folder`, for a run that removes it from the index.
pub fn without(current: &[PathBuf], folder: &Path) -> Vec<PathBuf> {
    current
        .iter()
        .filter(|existing| existing.as_path() != folder)
        .cloned()
        .collect()
}

/// The status after a run that removed a folder. Only the index changes, never the disk.
pub fn removed_message(folder: &Path) -> String {
    format!(
        "Removed {} from the list; its files on disk are untouched.",
        folder_name(folder)
    )
}

/// The folder's last part ("Taxes"), or the whole path for `/`.
pub fn folder_name(folder: &Path) -> String {
    match folder.file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => folder.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rows::make_row;
    use aidm_core::index::IndexedFile;

    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    fn row(path: &str) -> Row {
        let file = IndexedFile {
            path: PathBuf::from(path),
            hash: "h".into(),
            size: 1,
            mtime: std::time::SystemTime::UNIX_EPOCH,
        };
        make_row(&file, None, None)
    }

    #[test]
    fn check_folder_tells_each_case_apart() {
        let added = paths(&["/docs", "/home/taxes"]);
        assert_eq!(
            check_folder(&added, Path::new("/docs")),
            FolderCheck::AlreadyAdded
        );
        assert_eq!(
            check_folder(&added, Path::new("/docs/visa")),
            FolderCheck::Inside(PathBuf::from("/docs"))
        );
        assert_eq!(
            check_folder(&added, Path::new("/home")),
            FolderCheck::Contains(vec![PathBuf::from("/home/taxes")])
        );
        // A shared prefix is not nesting.
        assert_eq!(check_folder(&added, Path::new("/docs2")), FolderCheck::New);
    }

    #[test]
    fn plan_add_keeps_old_folders_and_skips_with_a_reason() {
        let plan = plan_add(
            &paths(&["/docs"]),
            &paths(&["/docs", "/docs/visa", "/rent", "/rent/2026"]),
        );

        // The added folder is never dropped from the run.
        assert_eq!(plan.folders, paths(&["/docs", "/rent"]));
        assert_eq!(
            plan.added,
            vec![AddedFolder {
                folder: PathBuf::from("/rent"),
                replaces: Vec::new()
            }]
        );
        assert_eq!(
            plan.skipped,
            vec![
                "Already added: docs".to_string(),
                "visa is inside docs, which is already added".to_string(),
                "2026 is inside rent, which is already added".to_string(),
            ]
        );
    }

    #[test]
    fn a_folder_containing_an_added_one_replaces_it() {
        // The owner's case: the repo root added after `fixtures/corpus/v1` inside it.
        let current = paths(&["/home/ai-tc/fixtures/corpus/v1", "/rent"]);
        let plan = plan_add(&current, &paths(&["/home/ai-tc"]));

        assert_eq!(plan.folders, paths(&["/rent", "/home/ai-tc"]));
        let rows = vec![
            row("/home/ai-tc/fixtures/corpus/v1/p60.pdf"),
            row("/home/ai-tc/docs/lease.pdf"),
            row("/rent/lease.pdf"),
        ];
        assert_eq!(
            added_message(&plan.added, &rows),
            vec!["Added ai-tc: 2 documents (replaces v1, which is inside it)".to_string()]
        );
    }

    #[test]
    fn choosing_a_subfolder_then_its_parent_in_one_dialog_adds_only_the_parent() {
        let plan = plan_add(&[], &paths(&["/docs/visa", "/docs"]));

        assert_eq!(plan.folders, paths(&["/docs"]));
        assert_eq!(
            plan.added,
            vec![AddedFolder {
                folder: PathBuf::from("/docs"),
                replaces: Vec::new()
            }]
        );
    }

    #[test]
    fn added_message_counts_documents_or_says_none_were_found() {
        let added = vec![
            AddedFolder {
                folder: PathBuf::from("/rent"),
                replaces: Vec::new(),
            },
            AddedFolder {
                folder: PathBuf::from("/empty"),
                replaces: Vec::new(),
            },
        ];
        let rows = vec![row("/docs/a.pdf"), row("/rent/lease.pdf")];

        assert_eq!(
            added_message(&added, &rows),
            vec![
                "Added rent: 1 document".to_string(),
                "No documents found in empty".to_string(),
            ]
        );
    }

    #[test]
    fn without_removes_only_that_folder() {
        let current = paths(&["/docs", "/docs/visa", "/rent"]);
        assert_eq!(
            without(&current, Path::new("/docs")),
            paths(&["/docs/visa", "/rent"])
        );
        assert!(removed_message(Path::new("/docs")).contains("untouched"));
    }
}
