//! Re-indexing, then classifying what is new, on a background thread (spec §7, steps 1–3).
//! The thread writes progress to a shared [`IndexJob`]; the UI reads it and sets `stop`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use anyhow::Context as _;
use doc_packer_core::db::{DbError, IndexDb, ReindexStep};
use doc_packer_core::pricing::Pricing;

use crate::backend::Backend;
use crate::classify_step::{ClassifySetup, classify_files, unclassified_files};
use crate::consent::{Consent, notice_gate};
use crate::meter::metered;
use crate::rows::{Row, make_row};

/// Progress of one indexing or classifying run, shared between the background thread and
/// the UI. Atomics, not a lock: the UI only ever needs a recent value, never a consistent pair.
#[derive(Debug, Default)]
pub struct IndexJob {
    /// Set before the run starts: this job classifies, it does not index.
    pub classifying: bool,
    /// True while core is still listing the folders; `total` then grows as files are found.
    pub walking: AtomicBool,
    pub done: AtomicUsize,
    pub total: AtomicUsize,
    /// Set by the UI. Indexing rolls back; classifying keeps what it stored. An `Arc` so a
    /// model call waiting for the first-run notice also sees it.
    pub stop: Arc<AtomicBool>,
}

impl IndexJob {
    pub fn classifying() -> IndexJob {
        IndexJob {
            classifying: true,
            ..IndexJob::default()
        }
    }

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

/// Re-indexes `folders` and returns the new list. Blocking. Pass every added folder: core
/// removes rows outside the folders it is given.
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

/// What classifying after an index run needs; the chat panel builds it, since it owns the
/// backend, the first-run notice and the meter.
pub struct ClassifyRun {
    pub backend: Backend,
    pub consent: Arc<Consent>,
    pub setup: ClassifySetup,
    /// `KEYCHAIN_SERVICE_ENV`, read on the UI thread like the other settings.
    pub keychain_service: Option<String>,
}

/// How a classify run ended. Either way, what was classified stays stored.
#[derive(Debug)]
pub enum ClassifyOutcome {
    /// `note` says what was classified; `None` when nothing was new.
    Finished {
        rows: Vec<Row>,
        note: Option<String>,
    },
    /// The user cancelled or did not allow sending. `left` files have no label yet.
    Stopped { rows: Vec<Row>, left: usize },
}

/// Extracts and classifies every indexed file with no stored classification. Blocking.
/// With nothing new, no provider is built: no Keychain read, no first-run notice.
pub fn run_classify(
    db_path: &Path,
    run: &ClassifyRun,
    job: &IndexJob,
    home: Option<&Path>,
) -> anyhow::Result<ClassifyOutcome> {
    let mut db = open_db(db_path)?;
    let files = unclassified_files(&db)?;
    if files.is_empty() {
        let rows = load_rows(&db, home)?;
        return Ok(ClassifyOutcome::Finished { rows, note: None });
    }
    job.total.store(files.len(), Ordering::Relaxed);
    let provider = run
        .backend
        .provider(&run.setup.config, run.keychain_service.as_deref())?;
    let pricing = Pricing::bundled().context("cannot read the bundled prices")?;
    // The gate asks before the meter counts, so a request the user refused is never counted.
    let metered = metered(
        &provider,
        run.setup.meter.clone(),
        Arc::new(pricing.clone()),
    );
    let gate = notice_gate(&metered, run.consent.clone(), job.stop.clone());
    let progress = |done, total| {
        job.done.store(done, Ordering::Relaxed);
        job.total.store(total, Ordering::Relaxed);
    };
    let report = classify_files(
        &run.setup, &gate, &pricing, &mut db, &files, &job.stop, &progress,
    )?;
    let rows = load_rows(&db, home)?;
    if report.stopped {
        let left = unclassified_files(&db)?.len();
        return Ok(ClassifyOutcome::Stopped { rows, left });
    }
    let note = report
        .summary(files.len())
        .map(|text| text.trim().to_string());
    Ok(ClassifyOutcome::Finished { rows, note })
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
    use crate::meter::SessionMeter;
    use crate::rows::Confidence;
    use doc_packer_core::classify::Classification;
    use doc_packer_core::provider::{
        ChatResponse, FinishReason, MockProvider, MockStep, ProviderConfig, Usage,
    };
    use doc_packer_core::types::{DocType, DocumentFields};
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

        // What `docpack classify` would have stored for this file.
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
            by_hand: false,
        };
        db.store_classification(&hash, &classification).unwrap();

        let rows = read_rows(&db_path, None).unwrap();

        assert_eq!(rows[0].doc_type, "passport");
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

    /// Two synthetic text PDFs from the corpus, so nothing needs a picture sent.
    fn corpus_docs() -> TempDir {
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/corpus/v1/jordan");
        let dir = TempDir::new().unwrap();
        fs::copy(
            corpus.join("passport.pdf"),
            dir.path().join("a-passport.pdf"),
        )
        .unwrap();
        fs::copy(corpus.join("p60-2025-26.pdf"), dir.path().join("b-p60.pdf")).unwrap();
        dir
    }

    fn classified(doc_type: &str) -> MockStep {
        let json = serde_json::json!({
            "doc_type": doc_type,
            "confidence": 0.95,
            "person_name": "Jordan Fixture",
            "issue_date": null,
            "expiry_date": null,
            "period_start": null,
            "period_end": null,
            "issuer": null,
            "evidence": "synthetic"
        });
        MockStep::Reply(ChatResponse {
            content: json.to_string(),
            tool_calls: Vec::new(),
            usage: Usage::default(),
            finish_reason: FinishReason::Stop,
            latency_ms: 1,
            ttft_ms: None,
        })
    }

    fn classify_run(backend: Backend, consent: Consent, cache: &Path) -> ClassifyRun {
        ClassifyRun {
            backend,
            consent: Arc::new(consent),
            setup: ClassifySetup {
                cache_dir: cache.to_path_buf(),
                config: ProviderConfig::default(),
                meter: Arc::new(SessionMeter::default()),
            },
            // Holds no key: a stray live call fails instead of using the owner's key.
            keychain_service: Some("aidm-test-no-such-key".to_string()),
        }
    }

    fn doc_types(rows: &[Row]) -> Vec<String> {
        rows.iter().map(|r| r.doc_type.clone()).collect()
    }

    #[test]
    fn a_new_folder_is_classified_after_indexing() {
        let docs = corpus_docs();
        let data = TempDir::new().unwrap();
        let db_path = data.path().join("index.sqlite");
        run_index(&db_path, &roots(&docs), &IndexJob::default(), None).unwrap();
        let mock = MockProvider::new(vec![classified("passport"), classified("p60")]);
        let run = classify_run(Backend::Mock(mock.clone()), Consent::allowed(), data.path());
        let job = IndexJob::classifying();

        let outcome = run_classify(&db_path, &run, &job, None).unwrap();

        let ClassifyOutcome::Finished { rows, note } = outcome else {
            panic!("expected Finished");
        };
        assert_eq!(doc_types(&rows), vec!["passport", "p60"]);
        assert_eq!(note.as_deref(), Some("Classified 2 of 2 new documents."));
        assert_eq!(job.progress(), (false, 2, 2));
        assert_eq!(mock.requests().len(), 2);
        // The labels are stored: the file list shows them after a restart too.
        assert_eq!(read_rows(&db_path, None).unwrap(), rows);
    }

    #[test]
    fn nothing_new_sends_nothing_and_never_reads_the_key() {
        let docs = docs(&["notes.txt"]);
        let data = TempDir::new().unwrap();
        let db_path = data.path().join("index.sqlite");
        run_index(&db_path, &roots(&docs), &IndexJob::default(), None).unwrap();
        // Live, and the notice not answered: either would fail or block if a call were made.
        let run = classify_run(Backend::Live, Consent::default(), data.path());

        let outcome = run_classify(&db_path, &run, &IndexJob::classifying(), None).unwrap();

        assert!(matches!(
            outcome,
            ClassifyOutcome::Finished { note: None, .. }
        ));
        assert!(!run.consent.is_waiting());
    }

    #[test]
    fn a_refused_notice_sends_nothing_and_leaves_the_files_for_later() {
        let docs = corpus_docs();
        let data = TempDir::new().unwrap();
        let db_path = data.path().join("index.sqlite");
        run_index(&db_path, &roots(&docs), &IndexJob::default(), None).unwrap();
        let mock = MockProvider::new(vec![classified("passport"), classified("p60")]);
        let consent = Consent::default();
        consent.answer(false);
        let run = classify_run(Backend::Mock(mock.clone()), consent, data.path());

        let outcome = run_classify(&db_path, &run, &IndexJob::classifying(), None).unwrap();

        let ClassifyOutcome::Stopped { rows, left } = outcome else {
            panic!("expected Stopped");
        };
        assert_eq!(left, 2);
        assert_eq!(rows.len(), 2);
        assert!(mock.requests().is_empty());
    }

    #[test]
    fn the_first_send_waits_for_the_notice_and_cancel_ends_the_wait() {
        let docs = corpus_docs();
        let data = TempDir::new().unwrap();
        let db_path = data.path().join("index.sqlite");
        run_index(&db_path, &roots(&docs), &IndexJob::default(), None).unwrap();
        let mock = MockProvider::new(vec![classified("passport"), classified("p60")]);
        let run = Arc::new(classify_run(
            Backend::Mock(mock.clone()),
            Consent::default(),
            data.path(),
        ));
        let job = Arc::new(IndexJob::classifying());
        let worker = {
            let (run, job, db_path) = (run.clone(), job.clone(), db_path.clone());
            std::thread::spawn(move || run_classify(&db_path, &run, &job, None))
        };
        while !run.consent.is_waiting() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(mock.requests().is_empty());

        job.request_stop();

        let outcome = worker.join().unwrap().unwrap();
        assert!(matches!(outcome, ClassifyOutcome::Stopped { left: 2, .. }));
        assert!(mock.requests().is_empty());
        assert!(!run.consent.is_waiting());
    }

    #[test]
    fn a_missing_folder_is_an_error_naming_it() {
        let err = canonical_folders(&[PathBuf::from("/nope/missing-folder")]).unwrap_err();
        assert!(err.to_string().contains("/nope/missing-folder"));
    }
}
