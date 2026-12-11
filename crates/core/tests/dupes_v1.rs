//! Duplicates on the v1 corpus, replayed from `evals/cassettes/v1` (no live model), checked
//! both ways against `evals/datasets/v1/duplicates.json`.

use std::collections::BTreeSet;
use std::fs;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use aidm_core::classify::{Classifier, DEFAULT_RETRY_BACKOFF};
use aidm_core::db::IndexDb;
use aidm_core::dupes::{candidates_from_index, find_duplicates};
use aidm_core::extract::{
    ConvertError, CoreGraphicsRenderer, ExtractError, Extractor, Page, RenderError, SipsConverter,
};
use aidm_core::packs::load_pack;
use aidm_core::planner::{Plan, PlanItem, load_documents};
use aidm_core::pricing::Pricing;
use aidm_core::provider::{Provider, ProviderConfig, ProviderError, ReplayProvider};
use aidm_core::rules::OwnerProfile;
use aidm_core::telemetry::{Step, TraceContext};
use aidm_core::verify::verify;
use chrono::NaiveDate;
use serde_json::Value;
use tempfile::TempDir;

/// Files that extract only on macOS (HEIC via `sips`, scans via CoreGraphics). Another
/// macOS version may convert to other bytes and miss on replay.
const MACOS_ONLY: [&str; 3] = [
    "jordan/IMG_0412.HEIC",
    "jordan/scan-2026-12-02.pdf",
    "priya/Scan 14.pdf",
];

/// Off macOS a macOS-only file can only fail as "not supported"; on macOS only as a
/// replay miss (another macOS version may convert to other bytes).
fn is_expected_skip(error: &ExtractError) -> bool {
    if cfg!(target_os = "macos") {
        matches!(
            error,
            ExtractError::Provider(ProviderError::ReplayMiss { .. })
        )
    } else {
        matches!(
            error,
            ExtractError::Render(RenderError::NotSupported)
                | ExtractError::Convert(ConvertError::NotSupported)
        )
    }
}

/// Must match `PAGE_SEPARATOR` in the CLI's classify: the joined text is in the cassette
/// key, so drift shows as replay misses.
const PAGE_SEPARATOR: &str = "\n\n";

fn repo_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative)
}

/// (first, second, kind) with paths relative to the corpus, first sorting before second.
type Pair = (String, String, String);

fn pair(a: &str, b: &str, kind: &str) -> Pair {
    let (first, second) = if a < b { (a, b) } else { (b, a) };
    (first.to_string(), second.to_string(), kind.to_string())
}

fn expected_pairs() -> BTreeSet<Pair> {
    let text = fs::read_to_string(repo_path("evals/datasets/v1/duplicates.json")).unwrap();
    let dataset: Value = serde_json::from_str(&text).unwrap();
    let mut pairs = BTreeSet::new();
    for group in dataset["groups"].as_array().unwrap() {
        let original = group["original"].as_str().unwrap();
        for copy in group["copies"].as_array().unwrap() {
            pairs.insert(pair(
                original,
                copy["file"].as_str().unwrap(),
                copy["kind"].as_str().unwrap(),
            ));
        }
    }
    pairs
}

fn joined_text(pages: &[Page]) -> String {
    let texts: Vec<&str> = pages
        .iter()
        .filter_map(|page| match page {
            Page::Text(text) => Some(text.as_str()),
            Page::Transcribed { text, .. } => Some(text.as_str()),
            Page::NoTextLayer => None,
        })
        .collect();
    texts.join(PAGE_SEPARATOR)
}

/// A dataset pair the finder misses on purpose: the vision model reads the photo's name as
/// "Sam Sampleton", and a name clash must keep another person's statement out (#116).
const KNOWN_MISS: (&str, &str) = (
    "priya/WhatsApp Image 2026-12-01.jpg",
    "priya/bank-statement-2026-11.pdf",
);

/// The v1 corpus indexed, extracted and classified from the recording.
struct Replayed {
    db: IndexDb,
    corpus: PathBuf,
    /// Files that could not be read here (the macOS-only files, off macOS).
    failed: BTreeSet<String>,
    _tmp: TempDir,
}

fn replay_v1() -> Replayed {
    let tmp = TempDir::new().unwrap();
    let corpus = fs::canonicalize(repo_path("fixtures/corpus/v1")).unwrap();
    let cache_dir = tmp.path().join("cache");
    fs::create_dir_all(&cache_dir).unwrap();

    let mut db = IndexDb::open(&tmp.path().join("index.sqlite")).unwrap();
    let report = db.reindex(&[&corpus]).unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    // The built-in defaults name the model the cassettes were recorded with.
    let config = ProviderConfig::default();
    let pricing = Pricing::bundled().unwrap();
    let provider = ReplayProvider::new(repo_path("evals/cassettes/v1"));
    let renderer = CoreGraphicsRenderer {
        cache_dir: cache_dir.clone(),
    };
    let extractor = Extractor {
        provider: &Provider::replay(&provider),
        vision: &config.vision,
        converter: &SipsConverter,
        renderer: Some(&renderer),
        cache_dir: &cache_dir,
        pricing: &pricing,
    };
    let classifier = Classifier {
        provider: &Provider::replay(&provider),
        primary: &config.classify,
        secondary: &config.secondary,
        pricing: &pricing,
        retry_backoff: DEFAULT_RETRY_BACKOFF,
    };

    let mut failed = BTreeSet::new();
    for file in db.current_files().unwrap() {
        let name = file
            .path
            .strip_prefix(&corpus)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let trace = TraceContext::new_run(Step::Extract);
        let extraction = match extractor.extract(&mut db, &file, &trace) {
            Ok(extraction) => extraction,
            Err(error) => {
                assert!(
                    MACOS_ONLY.contains(&name.as_str()) && is_expected_skip(&error),
                    "{name}: {error}"
                );
                eprintln!("skipped {name}: {error}");
                failed.insert(name);
                continue;
            }
        };
        let file_name = file
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        classifier
            .classify(
                &db,
                &file.hash,
                &file_name,
                &joined_text(&extraction.pages),
                &trace.next_step(Step::Classify),
                &mut |_| ControlFlow::Continue(()),
            )
            .unwrap_or_else(|error| panic!("{name}: {error}"));
    }
    // A miss is allowed only for a macOS-only file that failed above.
    assert!(
        provider.misses().is_empty() || !failed.is_empty(),
        "{:?}",
        provider.misses()
    );
    Replayed {
        db,
        corpus,
        failed,
        _tmp: tmp,
    }
}

#[test]
fn v1_duplicate_pairs_are_found_and_nothing_else() {
    let Replayed {
        db, corpus, failed, ..
    } = replay_v1();
    let candidates = candidates_from_index(&db).unwrap();
    let found: BTreeSet<Pair> = find_duplicates(&candidates)
        .iter()
        .map(|p| {
            let relative = |path: &PathBuf| {
                path.strip_prefix(&corpus)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            };
            pair(&relative(&p.first), &relative(&p.second), p.kind.as_str())
        })
        .collect();

    // Off macOS a pair with a file that could not be read cannot be found.
    let missed = pair(KNOWN_MISS.0, KNOWN_MISS.1, "near");
    assert!(expected_pairs().contains(&missed));
    let expected: BTreeSet<Pair> = expected_pairs()
        .into_iter()
        .filter(|(a, b, _)| !failed.contains(a) && !failed.contains(b))
        .filter(|p| *p != missed)
        .collect();
    // Pinned, so a pair silently dropped from the check fails here: 9 of the dataset's 10
    // when every file is read, at least 6 when the macOS-only files are not.
    if failed.is_empty() {
        assert_eq!(expected.len(), 9);
    }
    assert!(expected.len() >= 6, "{expected:?}");
    assert_eq!(found, expected);
}

/// Verify flags a plan that takes a payslip and its own scan, on the real v1 pair
/// (`payslip-2026-09.pdf` and `Scan 14.pdf`), when the scan can be read here.
#[test]
fn verify_flags_the_v1_scan_of_a_chosen_payslip() {
    let replayed = replay_v1();
    if replayed.failed.contains("priya/Scan 14.pdf") {
        return;
    }
    let documents = load_documents(&replayed.db).unwrap();
    let hash_of = |name: &str| {
        let path = replayed.corpus.join(name);
        let file = replayed.db.current_files().unwrap();
        file.into_iter().find(|f| f.path == path).unwrap().hash
    };
    let pack = load_pack(&repo_path("packs/uk-visa.yaml")).unwrap();
    let plan = Plan {
        items: vec![PlanItem {
            requirement_id: "payslips".to_string(),
            doc_ids: vec!["a".to_string(), "b".to_string()],
            hashes: vec![
                hash_of("priya/payslip-2026-09.pdf"),
                hash_of("priya/Scan 14.pdf"),
            ],
            rationale: "Two payslips.".to_string(),
        }],
        turns: 1,
    };
    let owner = OwnerProfile {
        name: "Priya Sampleton".to_string(),
        aliases: vec![],
    };
    let as_of = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();

    let verified = verify(&pack, &plan, &documents, as_of, &owner).unwrap();

    let payslips = verified
        .items
        .iter()
        .find(|item| item.requirement_id == "payslips")
        .unwrap();
    let flagged = payslips
        .warnings
        .iter()
        .any(|w| w.check == "no_duplicate_files" && w.reason.contains("files 1 and 2"));
    assert!(flagged, "{:?}", payslips.warnings);
}
