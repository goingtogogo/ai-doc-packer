//! Re-indexing, then classifying what is new, on a background thread (spec §7, steps 1–3).
//! The thread writes progress to a shared [`IndexJob`]; the UI reads it and sets `stop`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use doc_packer_core::db::{DbError, IndexDb, ReindexStep};
use doc_packer_core::index::IndexedFile;
use doc_packer_core::pricing::Pricing;

use crate::backend::Backend;
use crate::classify_step::{ClassifySetup, classify_files, unclassified_files};
use crate::consent::{Consent, send_gate};
use crate::follow::LABEL_LIMIT;
use crate::footer::FooterMessage;
use crate::meter::metered;
use crate::rows::{Row, make_row};

/// A run the user did not start shows in the footer only if it takes longer than this, so
/// the footer does not flash at every change on disk.
const QUIET_FOR: Duration = Duration::from_secs(1);

/// Progress of one indexing or classifying run, shared between the background thread and
/// the UI. Atomics, not a lock: the UI only ever needs a recent value, never a consistent pair.
#[derive(Debug, Default)]
pub struct IndexJob {
    /// Set before the run starts: this job classifies, it does not index.
    pub classifying: bool,
    /// Set when a change on disk started this run, not the user.
    quiet_since: Option<Instant>,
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

    /// For catching up with a change on disk.
    pub fn quiet() -> IndexJob {
        IndexJob {
            quiet_since: Some(Instant::now()),
            ..IndexJob::default()
        }
    }

    pub fn shows_progress(&self) -> bool {
        self.quiet_since.is_none_or(|at| at.elapsed() >= QUIET_FOR)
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

/// What comparing the folders with the index found.
#[derive(Debug, PartialEq, Eq)]
pub struct DiskCheck {
    /// False: something was added, changed or removed, so a [`run_sync`] is needed.
    pub matches: bool,
    /// The hashes of every indexed file with no label.
    pub unlabelled: HashSet<String>,
}

/// Compares `folders` with the index without reading any content. Blocking.
pub fn check_disk(db_path: &Path, folders: &[PathBuf]) -> anyhow::Result<DiskCheck> {
    let db = open_db(db_path)?;
    let matches = db
        .matches_disk(folders)
        .context("cannot compare the folders with the index")?;
    let unlabelled = hashes(&unclassified_files(&db)?);
    Ok(DiskCheck {
        matches,
        unlabelled,
    })
}

pub fn hashes(files: &[IndexedFile]) -> HashSet<String> {
    files.iter().map(|file| file.hash.clone()).collect()
}

/// The new files the user agreed to by adding their folder. Not those in a folder already
/// on the list: they were dropped in there, maybe while the dialog was open.
pub fn files_of_added(
    new_files: Vec<IndexedFile>,
    added: &[PathBuf],
    before: &[PathBuf],
) -> Vec<IndexedFile> {
    let inside = |file: &IndexedFile, folders: &[PathBuf]| {
        folders.iter().any(|folder| file.path.starts_with(folder))
    };
    new_files
        .into_iter()
        .filter(|file| inside(file, added) && !inside(file, before))
        .collect()
}

/// [`run_index`], which also returns the unlabelled files whose content the
/// index had never held: a moved file, or one left unlabelled earlier, is not among them.
pub fn run_sync(
    db_path: &Path,
    folders: &[PathBuf],
    job: &IndexJob,
    home: Option<&Path>,
) -> anyhow::Result<(IndexOutcome, Vec<IndexedFile>)> {
    let db = open_db(db_path)?;
    let known = hashes(&db.files().context("cannot read the index")?);
    let outcome = run_index(db_path, folders, job, home)?;
    let mut new_files = unclassified_files(&db)?;
    new_files.retain(|file| !known.contains(&file.hash));
    Ok((outcome, new_files))
}

/// Which unlabelled files a classify run may send, by content hash.
#[derive(Debug, Clone)]
pub enum FilesToLabel {
    /// The user said yes to these, or they are a small batch.
    Only(HashSet<String>),
    /// Everything but `held`, as long as no more than [`LABEL_LIMIT`] of it is outside
    /// `agreed`; above that, only what is agreed.
    WithinLimit {
        held: HashSet<String>,
        agreed: HashSet<String>,
    },
}

impl FilesToLabel {
    /// The files of the latest index run that still need a label and may be sent. Counted
    /// from the index, so files the app forgot about (a restart, a cancel) still count.
    pub fn pick(&self, db: &IndexDb) -> anyhow::Result<Vec<IndexedFile>> {
        let mut files = unclassified_files(db)?;
        match self {
            FilesToLabel::Only(only) => files.retain(|file| only.contains(&file.hash)),
            FilesToLabel::WithinLimit { held, agreed } => {
                files.retain(|file| !held.contains(&file.hash));
                let not_agreed = files.iter().filter(|f| !agreed.contains(&f.hash)).count();
                if not_agreed > LABEL_LIMIT {
                    files.retain(|file| agreed.contains(&file.hash));
                }
            }
        }
        Ok(files)
    }
}

/// What classifying after an index run needs; the chat panel builds it, since it owns the
/// backend, the first-run notice and the meter.
pub struct ClassifyRun {
    pub backend: Backend,
    pub consent: Arc<Consent>,
    pub setup: ClassifySetup,
    /// `KEYCHAIN_SERVICE_ENV`, read on the UI thread like the other settings.
    pub keychain_service: Option<String>,
    pub files: FilesToLabel,
}

/// How a classify run ended. Either way, what was classified stays stored.
#[derive(Debug)]
pub enum ClassifyOutcome {
    /// `problem` says that some files got no label; the labels that worked show in the list.
    Finished {
        rows: Vec<Row>,
        problem: Option<FooterMessage>,
    },
    /// The user cancelled or did not allow sending. `left` files have no label yet.
    Stopped { rows: Vec<Row>, left: usize },
}

/// Extracts and classifies the files of `run` with no stored classification. Blocking.
/// With nothing new, no provider is built: no Keychain read, no first-run notice.
pub fn run_classify(
    db_path: &Path,
    run: &ClassifyRun,
    job: &IndexJob,
    home: Option<&Path>,
) -> anyhow::Result<ClassifyOutcome> {
    let mut db = open_db(db_path)?;
    let files = run.files.pick(&db)?;
    if files.is_empty() {
        let rows = load_rows(&db, home)?;
        return Ok(ClassifyOutcome::Finished {
            rows,
            problem: None,
        });
    }
    job.total.store(files.len(), Ordering::Relaxed);
    let keychain_service = run.keychain_service.as_deref();
    let provider = match run
        .setup
        .provider(&run.backend, keychain_service, &job.stop)
    {
        // Cancel while the model on this Mac was starting.
        Err(_) if job.stop.load(Ordering::Relaxed) => {
            return Ok(ClassifyOutcome::Stopped {
                rows: load_rows(&db, home)?,
                left: files.len(),
            });
        }
        provider => provider?,
    };
    let pricing = Pricing::bundled().context("cannot read the bundled prices")?;
    // The gate asks before the meter counts, so a request the user refused is never counted.
    let metered = metered(
        &provider,
        run.setup.meter.clone(),
        Arc::new(pricing.clone()),
    );
    let on_this_mac = run.setup.local_model.is_some();
    let gate = send_gate(&metered, on_this_mac, run.consent.clone(), job.stop.clone());
    let progress = |done, total| {
        job.done.store(done, Ordering::Relaxed);
        job.total.store(total, Ordering::Relaxed);
    };
    let report = classify_files(
        &run.setup, &gate, &pricing, &mut db, &files, &job.stop, &progress,
    )?;
    let rows = load_rows(&db, home)?;
    if report.stopped {
        let left = run.files.pick(&db)?.len();
        return Ok(ClassifyOutcome::Stopped { rows, left });
    }
    let problem = report.problem();
    Ok(ClassifyOutcome::Finished { rows, problem })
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

/// The same folders, or an error naming the first one that can't be opened.
pub fn readable_folders(folders: Vec<PathBuf>) -> anyhow::Result<Vec<PathBuf>> {
    for folder in &folders {
        std::fs::read_dir(folder).with_context(|| format!("cannot read {}", folder.display()))?;
    }
    Ok(folders)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::follow::Follower;
    use crate::local_model::LocalModel;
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
        let message = crate::folders::added_messages(&plan.added, &rows);
        assert_eq!(message.len(), 1);
        assert!(
            message[0].full.contains(": 2 documents (replaces v1"),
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
        let message = crate::folders::added_messages(&plan.added, &rows);
        assert!(
            message[0].full.starts_with("No documents found in"),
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
                local_model: None,
                meter: Arc::new(SessionMeter::default()),
            },
            // Holds no key: a stray live call fails instead of using the owner's key.
            keychain_service: Some("aidm-test-no-such-key".to_string()),
            files: Follower::default().within_limit(),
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

        let ClassifyOutcome::Finished { rows, problem } = outcome else {
            panic!("expected Finished");
        };
        assert_eq!(doc_types(&rows), vec!["passport", "p60"]);
        assert_eq!(problem, None, "labels that worked need no message");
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
            ClassifyOutcome::Finished { problem: None, .. }
        ));
        assert!(!run.consent.is_waiting());
    }

    #[test]
    fn a_model_on_this_mac_that_cannot_start_leaves_the_files_for_later() {
        let docs = corpus_docs();
        let data = TempDir::new().unwrap();
        let db_path = data.path().join("index.sqlite");
        run_index(&db_path, &roots(&docs), &IndexJob::default(), None).unwrap();
        // In tests its files are never found.
        let mut run = classify_run(Backend::Live, Consent::default(), data.path());
        run.setup.config = ProviderConfig::local();
        run.setup.local_model = Some(LocalModel::default());

        let job = IndexJob::classifying();
        assert!(run_classify(&db_path, &run, &job, None).is_err());
        // No keyword label is stored, which would never be asked about again.
        let left = run.files.pick(&open_db(&db_path).unwrap()).unwrap();
        assert_eq!(left.len(), 2);

        job.request_stop();
        let stopped = run_classify(&db_path, &run, &job, None).unwrap();
        assert!(matches!(stopped, ClassifyOutcome::Stopped { left: 2, .. }));
    }

    #[test]
    fn a_model_on_this_mac_that_ends_while_labelling_leaves_no_guess() {
        let docs = corpus_docs();
        let data = TempDir::new().unwrap();
        let db_path = data.path().join("index.sqlite");
        run_index(&db_path, &roots(&docs), &IndexJob::default(), None).unwrap();
        let mock = MockProvider::new(vec![classified("passport"), MockStep::Stall]);
        let mut run = classify_run(Backend::Mock(mock.clone()), Consent::default(), data.path());
        run.setup.local_model = Some(LocalModel::default());
        let sent = mock.clone();
        let gone = doc_packer_core::provider::Provider::mock(&mock)
            .with_stop_check(Arc::new(move || sent.bodies().len() > 1));
        let mut db = open_db(&db_path).unwrap();
        let files = run.files.pick(&db).unwrap();

        let stop = AtomicBool::new(false);
        let pricing = Pricing::bundled().unwrap();
        let result = classify_files(
            &run.setup,
            &gone,
            &pricing,
            &mut db,
            &files,
            &stop,
            &|_, _| {},
        );

        let message = result.err().unwrap().to_string();
        assert!(message.contains("AI on this Mac stopped"), "{message}");
        assert_eq!(run.files.pick(&db).unwrap().len(), files.len() - 1);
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

    /// Labels two new files with a model that goes silent, and presses Stop.
    fn stop_while_stalled(docs: &TempDir) {
        let data = TempDir::new().unwrap();
        let db_path = data.path().join("index.sqlite");
        run_index(&db_path, &roots(docs), &IndexJob::default(), None).unwrap();
        let mock = MockProvider::new(vec![MockStep::Stall]);
        let mut run = classify_run(Backend::Mock(mock.clone()), Consent::allowed(), data.path());
        // A stall nobody stops fails the test in seconds, not after the real 60 s.
        run.setup.config.vision.timeout_secs = 5;
        run.setup.config.classify.timeout_secs = 5;
        let meter = run.setup.meter.clone();
        let job = Arc::new(IndexJob::classifying());
        let worker = {
            let (job, db_path) = (job.clone(), db_path.clone());
            std::thread::spawn(move || run_classify(&db_path, &run, &job, None))
        };
        // The body is logged once the call is with the server, so Stop comes after that.
        while mock.bodies().is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        job.request_stop();

        let outcome = worker.join().unwrap().unwrap();
        assert!(matches!(outcome, ClassifyOutcome::Stopped { left: 2, .. }));
        assert_eq!(mock.bodies().len(), 1);
        // Ended by Stop, not by the time limit.
        let traces = IndexDb::open(&db_path).unwrap().traces().unwrap().traces;
        let statuses: Vec<&str> = traces.iter().map(|trace| trace.status()).collect();
        assert_eq!(statuses, ["cancelled"]);
        // The status bar's cost is the one in the trace.
        assert!(meter.stats().cost_usd > 0.0);
        assert_eq!(Some(meter.stats().cost_usd), traces[0].cost_usd);
    }

    #[test]
    fn stop_ends_a_stalled_image_and_sends_no_more() {
        stop_while_stalled(&docs(&["a.png", "b.png"]));
    }

    #[test]
    fn stop_ends_a_stalled_label_and_sends_no_more() {
        stop_while_stalled(&corpus_docs());
    }

    fn sync(db_path: &Path, folders: &[PathBuf]) -> (Vec<Row>, HashSet<String>) {
        let (outcome, new) = run_sync(db_path, folders, &IndexJob::quiet(), None).unwrap();
        (finished_rows(outcome), hashes(&new))
    }

    #[test]
    fn a_sync_follows_added_changed_and_removed_files_and_names_the_new_ones() {
        let docs = docs(&["old.pdf"]);
        let data = TempDir::new().unwrap();
        let db_path = data.path().join("index.sqlite");
        let folders = roots(&docs);
        run_index(&db_path, &folders, &IndexJob::default(), None).unwrap();
        let check = || check_disk(&db_path, &folders).unwrap().matches;
        assert!(check());

        // `old.pdf` has no label either, but it is not new.
        fs::write(docs.path().join("scan.pdf"), b"scan").unwrap();
        assert!(!check());
        let (rows, new) = sync(&db_path, &folders);
        assert_eq!(names(&rows), vec!["old.pdf", "scan.pdf"]);
        assert_eq!(new.len(), 1);

        // Edited: new content, so it needs a new label.
        fs::write(docs.path().join("scan.pdf"), b"scan, second page").unwrap();
        assert!(!check());
        let (_, edited) = sync(&db_path, &folders);
        assert_eq!(edited.len(), 1);
        assert_ne!(edited, new);

        fs::rename(docs.path().join("scan.pdf"), docs.path().join("id.pdf")).unwrap();
        let (rows, new) = sync(&db_path, &folders);
        assert_eq!(names(&rows), vec!["id.pdf", "old.pdf"]);
        assert!(new.is_empty(), "a renamed file is not new");

        fs::remove_file(docs.path().join("id.pdf")).unwrap();
        assert!(!check());
        let (rows, new) = sync(&db_path, &folders);
        assert_eq!(names(&rows), vec!["old.pdf"]);
        assert!(new.is_empty());
        assert!(check());
    }

    #[test]
    fn the_apps_own_moves_and_copies_need_no_second_index() {
        let docs = docs(&["a.pdf", "b.pdf"]);
        let folders = roots(&docs);
        let target = folders[0].join("visa");
        fs::create_dir(&target).unwrap();
        let data = TempDir::new().unwrap();
        let db_path = data.path().join("index.sqlite");
        run_index(&db_path, &folders, &IndexJob::default(), None).unwrap();

        use crate::user_actions::{FileAction, run_action, undo};
        let moved = FileAction::Move {
            files: vec![folders[0].join("a.pdf")],
            target: target.clone(),
        };
        let copied = FileAction::Copy {
            files: vec![folders[0].join("b.pdf")],
            target: target.clone(),
        };
        let matches = || check_disk(&db_path, &folders).unwrap().matches;
        let outcome = run_action(&db_path, &folders, &moved).unwrap();
        assert!(target.join("a.pdf").exists());
        assert!(matches());
        run_action(&db_path, &folders, &copied).unwrap();
        assert!(target.join("b.pdf").exists());
        assert!(matches());
        undo(&db_path, &folders, outcome.operation_id.unwrap()).unwrap();
        assert!(matches());
    }

    #[test]
    fn a_file_dropped_from_finder_is_found_as_new_so_it_gets_a_label() {
        use crate::user_actions::{FileAction, run_action};
        let docs = docs(&["a.pdf"]);
        let desktop = self::docs(&["letter.pdf"]);
        let folders = roots(&docs);
        let data = TempDir::new().unwrap();
        let db_path = data.path().join("index.sqlite");
        run_index(&db_path, &folders, &IndexJob::default(), None).unwrap();

        let dropped = FileAction::CopyDropped {
            files: vec![desktop.path().join("letter.pdf")],
            target: folders[0].clone(),
        };
        run_action(&db_path, &folders, &dropped).unwrap();

        assert!(!check_disk(&db_path, &folders).unwrap().matches);
        let (rows, new) = sync(&db_path, &folders);
        assert_eq!(names(&rows), vec!["a.pdf", "letter.pdf"]);
        assert_eq!(new.len(), 1);
    }

    #[test]
    fn only_the_new_file_is_sent_not_an_older_unlabelled_one() {
        let docs = corpus_docs();
        let data = TempDir::new().unwrap();
        let db_path = data.path().join("index.sqlite");
        let folders = roots(&docs);
        let new_file = docs.path().join("b-p60.pdf");
        let content = fs::read(&new_file).unwrap();
        fs::remove_file(&new_file).unwrap();
        run_index(&db_path, &folders, &IndexJob::default(), None).unwrap();
        fs::write(&new_file, content).unwrap();
        let (_, new) = sync(&db_path, &folders);
        assert_eq!(new.len(), 1);
        assert_eq!(check_disk(&db_path, &folders).unwrap().unlabelled.len(), 2);

        let mock = MockProvider::new(vec![classified("p60")]);
        let mut run = classify_run(Backend::Mock(mock.clone()), Consent::allowed(), data.path());
        run.files = FilesToLabel::Only(new.clone());
        let outcome = run_classify(&db_path, &run, &IndexJob::classifying(), None).unwrap();

        let ClassifyOutcome::Finished { rows, .. } = outcome else {
            panic!("expected Finished");
        };
        assert_eq!(rows[1].doc_type, "p60");
        assert_eq!(mock.requests().len(), 1);
        // Labelled, so it is not asked for again.
        let check = check_disk(&db_path, &folders).unwrap();
        assert!(check.unlabelled.is_disjoint(&new));
    }

    /// `count` readable text PDFs, each with its own content.
    fn many_docs(count: usize) -> TempDir {
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/corpus/v1/jordan");
        let pdf = fs::read(corpus.join("passport.pdf")).unwrap();
        let dir = TempDir::new().unwrap();
        for n in 0..count {
            let mut content = pdf.clone();
            content.extend(format!("\n% copy {n}\n").bytes());
            fs::write(dir.path().join(format!("{n}.pdf")), content).unwrap();
        }
        dir
    }

    #[test]
    fn after_a_restart_nothing_above_the_limit_is_sent_until_the_user_says_yes() {
        let count = LABEL_LIMIT + 1;
        let docs = many_docs(count);
        let folders = roots(&docs);
        let data = TempDir::new().unwrap();
        let db_path = data.path().join("index.sqlite");
        // An earlier session indexed them; its question was declined or never answered.
        sync(&db_path, &folders);

        // A new session knows nothing about them: a message or a folder add sends none.
        let mut follower = Follower::default();
        let mock = MockProvider::new(vec![classified("passport"); count]);
        let mut run = classify_run(Backend::Mock(mock.clone()), Consent::allowed(), data.path());
        run.files = follower.within_limit();
        run_classify(&db_path, &run, &IndexJob::classifying(), None).unwrap();
        assert!(mock.requests().is_empty());

        let check = check_disk(&db_path, &folders).unwrap();
        assert!(check.matches);
        assert_eq!(follower.take_batch(&check.unlabelled), None);
        assert_eq!(follower.question(), Some(count));

        run.files = FilesToLabel::Only(follower.accept());
        run_classify(&db_path, &run, &IndexJob::classifying(), None).unwrap();
        assert_eq!(mock.requests().len(), count);
    }

    #[test]
    fn files_found_after_a_cancelled_index_run_still_need_a_yes() {
        let docs = many_docs(LABEL_LIMIT + 1);
        let folders = roots(&docs);
        let data = TempDir::new().unwrap();
        let db_path = data.path().join("index.sqlite");
        let job = IndexJob::quiet();
        job.request_stop();
        let (outcome, new) = run_sync(&db_path, &folders, &job, None).unwrap();
        assert!(matches!(outcome, IndexOutcome::Cancelled));
        assert!(new.is_empty());

        // The next message indexes the folders itself, then picks what to send.
        run_index(&db_path, &folders, &IndexJob::default(), None).unwrap();
        let db = IndexDb::open(&db_path).unwrap();
        let mut follower = Follower::default();
        assert!(follower.within_limit().pick(&db).unwrap().is_empty());

        // Once agreed to, a cancelled labelling run can go on with the next message.
        follower.take_batch(&check_disk(&db_path, &folders).unwrap().unlabelled);
        follower.accept();
        let picked = follower.within_limit().pick(&db).unwrap();
        assert_eq!(picked.len(), LABEL_LIMIT + 1);
    }

    #[test]
    fn adding_a_folder_agrees_to_its_files_but_not_to_others_dropped_in_before() {
        let old = many_docs(LABEL_LIMIT + 1);
        let added = docs(&["a.pdf", "b.pdf"]);
        let before = roots(&old);
        let new_folder = roots(&added);
        let both = [before.clone(), new_folder.clone()].concat();
        let data = TempDir::new().unwrap();
        let db_path = data.path().join("index.sqlite");
        let (_, new) = run_sync(&db_path, &both, &IndexJob::default(), None).unwrap();

        let mut follower = Follower::default();
        follower.agree(hashes(&files_of_added(new, &new_folder, &before)));

        let db = IndexDb::open(&db_path).unwrap();
        let picked = follower.within_limit().pick(&db).unwrap();
        let picked: Vec<String> = picked
            .iter()
            .map(|file| doc_packer_core::index::file_name(&file.path))
            .collect();
        assert_eq!(picked, vec!["a.pdf", "b.pdf"]);
    }

    #[test]
    fn a_missing_folder_is_an_error_naming_it() {
        let err = canonical_folders(&[PathBuf::from("/nope/missing-folder")]).unwrap_err();
        assert!(err.to_string().contains("/nope/missing-folder"));
    }
}
