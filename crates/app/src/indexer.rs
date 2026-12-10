//! Indexing for the app: runs core's re-index on a background thread, with progress the
//! UI can read and a stop button it can press.
//!
//! Kept free of GPUI types so it can be unit-tested without opening a window. The UI
//! shares one [`IndexJob`] with the background thread: the thread writes progress into
//! it, the UI reads it on each frame and sets `stop` when the user cancels.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use aidm_core::db::{DbError, IndexDb, ReindexStep};
use anyhow::Context as _;

use crate::rows::{Row, make_row};

/// Progress of one indexing run, shared between the background thread and the UI.
/// Atomics, not a lock: the UI only ever needs a recent value, never a consistent pair.
#[derive(Debug, Default)]
pub struct IndexJob {
    /// True while core is still listing the folders; `total` then grows as files are found.
    pub walking: AtomicBool,
    pub done: AtomicUsize,
    pub total: AtomicUsize,
    /// Set by the UI; the run stops before the next file and rolls back.
    pub stop: AtomicBool,
}

impl IndexJob {
    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// `(walking, done, total)` for the progress text.
    pub fn progress(&self) -> (bool, usize, usize) {
        (
            self.walking.load(Ordering::Relaxed),
            self.done.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
        )
    }
}

/// How an indexing run ended.
#[derive(Debug)]
pub enum IndexOutcome {
    /// The index now matches the folders. `unreadable` counts paths that could not be read.
    Finished { rows: Vec<Row>, unreadable: usize },
    /// The user cancelled; the index is as it was before the run.
    Cancelled,
}

/// Re-indexes `folders` into the database at `db_path` and returns the new list.
/// Blocking: call it on a background thread.
///
/// `folders` must be every folder the user added, not just a new one: core removes rows
/// outside the folders it is given.
pub fn run_index(
    db_path: &Path,
    folders: &[PathBuf],
    job: &IndexJob,
    home: Option<&Path>,
) -> anyhow::Result<IndexOutcome> {
    let mut db = open_db(db_path)?;
    let result = db.reindex_with_progress(folders, |progress| {
        job.walking.store(progress.walking, Ordering::Relaxed);
        job.done.store(progress.done, Ordering::Relaxed);
        job.total.store(progress.total, Ordering::Relaxed);
        if job.stop_requested() {
            ReindexStep::Stop
        } else {
            ReindexStep::Continue
        }
    });
    let report = match result {
        Ok(report) => report,
        Err(DbError::Stopped) => return Ok(IndexOutcome::Cancelled),
        Err(err) => return Err(err).context("re-index failed"),
    };
    let rows = load_rows(&db, home)?;
    Ok(IndexOutcome::Finished {
        rows,
        unreadable: report.errors.len(),
    })
}

/// Reads the list from the database without re-indexing (used at start-up).
/// Blocking: call it on a background thread.
pub fn read_rows(db_path: &Path, home: Option<&Path>) -> anyhow::Result<Vec<Row>> {
    let db = open_db(db_path)?;
    load_rows(&db, home)
}

fn open_db(db_path: &Path) -> anyhow::Result<IndexDb> {
    IndexDb::open(db_path)
        .with_context(|| format!("cannot open index database {}", db_path.display()))
}

/// Every indexed file with its stored classification, sorted by path.
fn load_rows(db: &IndexDb, home: Option<&Path>) -> anyhow::Result<Vec<Row>> {
    let files = db.files().context("cannot read the index")?;
    let mut rows = Vec::with_capacity(files.len());
    for file in &files {
        let classification = db
            .classification(&file.hash)
            .context("cannot read a classification")?;
        rows.push(make_row(file, classification.as_ref(), home));
    }
    Ok(rows)
}

/// Makes each chosen folder absolute and canonical, as core requires. A folder that cannot
/// be resolved is an error naming it, before the index is touched.
pub fn canonical_folders(chosen: &[PathBuf]) -> anyhow::Result<Vec<PathBuf>> {
    chosen
        .iter()
        .map(|dir| {
            std::fs::canonicalize(dir).with_context(|| format!("cannot use {}", dir.display()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rows::Confidence;
    use aidm_core::classify::Classification;
    use aidm_core::types::{DocType, DocumentFields};
    use std::fs;
    use tempfile::TempDir;

    /// Synthetic documents only: a few bytes each, made up here.
    fn docs(names: &[&str]) -> TempDir {
        let dir = TempDir::new().unwrap();
        for name in names {
            fs::write(dir.path().join(name), name.as_bytes()).unwrap();
        }
        dir
    }

    fn roots(dir: &TempDir) -> Vec<PathBuf> {
        canonical_folders(&[dir.path().to_path_buf()]).unwrap()
    }

    #[test]
    fn indexing_lists_the_files_and_reports_progress() {
        let docs = docs(&["a.pdf", "b.pdf", "notes.txt"]);
        let db_dir = TempDir::new().unwrap();
        let db_path = db_dir.path().join("index.sqlite");
        let job = IndexJob::default();

        let outcome = run_index(&db_path, &roots(&docs), &job, None).unwrap();

        let IndexOutcome::Finished { rows, unreadable } = outcome else {
            panic!("expected Finished");
        };
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        // notes.txt is not a supported document.
        assert_eq!(names, vec!["a.pdf", "b.pdf"]);
        assert_eq!(unreadable, 0);
        assert_eq!(job.progress(), (false, 2, 2));
        // The list survives a restart: it is read back from the database.
        assert_eq!(read_rows(&db_path, None).unwrap(), rows);
    }

    #[test]
    fn cancelling_leaves_the_index_as_it_was() {
        let first = docs(&["a.pdf"]);
        let second = docs(&["b.pdf", "c.pdf"]);
        let db_dir = TempDir::new().unwrap();
        let db_path = db_dir.path().join("index.sqlite");
        run_index(&db_path, &roots(&first), &IndexJob::default(), None).unwrap();

        // The user adds a second folder and cancels straight away.
        let job = IndexJob::default();
        job.request_stop();
        let mut both = roots(&first);
        both.extend(roots(&second));
        let outcome = run_index(&db_path, &both, &job, None).unwrap();

        assert!(matches!(outcome, IndexOutcome::Cancelled));
        let names: Vec<String> = read_rows(&db_path, None)
            .unwrap()
            .into_iter()
            .map(|r| r.name)
            .collect();
        assert_eq!(names, vec!["a.pdf"]);
    }

    #[test]
    fn stored_classification_shows_in_the_row() {
        let docs = docs(&["p.pdf"]);
        let db_dir = TempDir::new().unwrap();
        let db_path = db_dir.path().join("index.sqlite");
        run_index(&db_path, &roots(&docs), &IndexJob::default(), None).unwrap();

        // What `aidm classify` would have stored for this file.
        let db = IndexDb::open(&db_path).unwrap();
        let hash = db.files().unwrap()[0].hash.clone();
        let classification = Classification {
            fields: DocumentFields {
                doc_type: DocType::Passport,
                confidence: 0.6,
                person_name: None,
                issue_date: None,
                expiry_date: "2031-05-01".parse().ok(),
                period_start: None,
                period_end: None,
                issuer: None,
                evidence: None,
            },
            fallback_level: 3,
            model: "heuristic".into(),
            prompt_version: None,
        };
        db.store_classification(&hash, &classification).unwrap();

        let rows = read_rows(&db_path, None).unwrap();

        assert_eq!(rows[0].doc_type, "passport");
        assert_eq!(rows[0].key_date, "May 1, 2031");
        assert_eq!(rows[0].confidence, Confidence::Medium);
    }

    fn names(rows: &[Row]) -> Vec<String> {
        rows.iter().map(|r| r.name.clone()).collect()
    }

    fn finished_rows(outcome: IndexOutcome) -> Vec<Row> {
        match outcome {
            IndexOutcome::Finished { rows, .. } => rows,
            IndexOutcome::Cancelled => panic!("expected Finished"),
        }
    }

    #[test]
    fn adding_the_parent_of_an_added_folder_indexes_it_and_says_so() {
        // The owner's case: `corpus/v1` was added, then the whole repo folder around it.
        let repo = docs(&["readme.pdf"]);
        let inner = repo.path().join("corpus").join("v1");
        fs::create_dir_all(&inner).unwrap();
        fs::write(inner.join("p60.pdf"), b"p60").unwrap();
        let db_dir = TempDir::new().unwrap();
        let db_path = db_dir.path().join("index.sqlite");
        let first = canonical_folders(&[inner]).unwrap();
        run_index(&db_path, &first, &IndexJob::default(), None).unwrap();

        let plan = crate::folders::plan_add(&first, &roots(&repo));
        let outcome = run_index(&db_path, &plan.folders, &IndexJob::default(), None).unwrap();
        let rows = finished_rows(outcome);

        assert_eq!(plan.folders, roots(&repo));
        assert_eq!(names(&rows), vec!["p60.pdf", "readme.pdf"]);
        let message = crate::folders::added_message(&plan.added, &rows);
        assert_eq!(message.len(), 1);
        assert!(
            message[0].contains(": 2 documents (replaces v1"),
            "{message:?}"
        );
    }

    #[test]
    fn a_folder_with_no_documents_says_so_and_keeps_the_others() {
        let first = docs(&["a.pdf"]);
        let empty = docs(&["notes.txt"]);
        let db_dir = TempDir::new().unwrap();
        let db_path = db_dir.path().join("index.sqlite");
        run_index(&db_path, &roots(&first), &IndexJob::default(), None).unwrap();

        let plan = crate::folders::plan_add(&roots(&first), &roots(&empty));
        let outcome = run_index(&db_path, &plan.folders, &IndexJob::default(), None).unwrap();
        let rows = finished_rows(outcome);

        assert_eq!(names(&rows), vec!["a.pdf"]);
        let message = crate::folders::added_message(&plan.added, &rows);
        assert!(
            message[0].starts_with("No documents found in"),
            "{message:?}"
        );
    }

    #[test]
    fn removing_a_folder_drops_its_rows_but_not_its_files() {
        let first = docs(&["a.pdf"]);
        let second = docs(&["b.pdf"]);
        let db_dir = TempDir::new().unwrap();
        let db_path = db_dir.path().join("index.sqlite");
        let mut both = roots(&first);
        both.extend(roots(&second));
        run_index(&db_path, &both, &IndexJob::default(), None).unwrap();

        let left = crate::folders::without(&both, &roots(&second)[0]);
        let outcome = run_index(&db_path, &left, &IndexJob::default(), None).unwrap();

        assert_eq!(names(&finished_rows(outcome)), vec!["a.pdf"]);
        assert!(second.path().join("b.pdf").exists());
    }

    #[test]
    fn a_missing_folder_is_an_error_naming_it() {
        let err = canonical_folders(&[PathBuf::from("/nope/missing-folder")]).unwrap_err();
        assert!(err.to_string().contains("/nope/missing-folder"));
    }
}
