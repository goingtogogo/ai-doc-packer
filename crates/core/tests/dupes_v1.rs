//! The duplicate finder on the v1 corpus: index, extract and classify every file from the
//! committed v1 recording (`evals/cassettes/v1`), then check the pairs found against
//! `evals/datasets/v1/duplicates.json`. Every pair found must be in the dataset and every
//! dataset pair must be found, so both precision and recall are checked.
//! No live model is called (CLAUDE.md "Money"): `ReplayProvider` never touches the network.

use std::collections::BTreeSet;
use std::fs;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use aidm_core::classify::{Classifier, DEFAULT_RETRY_BACKOFF};
use aidm_core::db::IndexDb;
use aidm_core::dupes::{candidates_from_index, find_duplicates};
use aidm_core::extract::{CoreGraphicsRenderer, Extractor, Page, SipsConverter};
use aidm_core::pricing::Pricing;
use aidm_core::provider::{ProviderConfig, ReplayProvider};
use aidm_core::telemetry::{Step, TraceContext};
use serde_json::Value;
use tempfile::TempDir;

/// Files that only extract on macOS: HEIC needs `sips`, scanned PDF pages need
/// CoreGraphics. Elsewhere (the Ubuntu CI job) they fail before any model call, so their
/// pairs cannot be found there. They are still checked on macOS (`core-macos.yml`).
const MACOS_ONLY: [&str; 3] = [
    "jordan/IMG_0412.HEIC",
    "jordan/scan-2026-12-02.pdf",
    "priya/Scan 14.pdf",
];

/// Must match `PAGE_SEPARATOR` in `crates/cli/src/classify_cmd.rs`: the joined text is
/// part of the classify request, so it is part of the cassette key. If they drift, this
/// test fails with replay misses rather than passing on wrong data.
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

#[test]
fn v1_duplicate_pairs_are_found_and_nothing_else() {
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
        provider: &provider,
        vision: &config.vision,
        converter: &SipsConverter,
        renderer: Some(&renderer),
        cache_dir: &cache_dir,
        pricing: &pricing,
    };
    let classifier = Classifier {
        provider: &provider,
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
                // Only the macOS-only files may fail, and only off macOS.
                assert!(
                    !cfg!(target_os = "macos") && MACOS_ONLY.contains(&name.as_str()),
                    "{name}: {error}"
                );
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
    assert!(provider.misses().is_empty(), "{:?}", provider.misses());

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
    let expected: BTreeSet<Pair> = expected_pairs()
        .into_iter()
        .filter(|(a, b, _)| !failed.contains(a) && !failed.contains(b))
        .collect();
    // Pinned, so a pair silently dropped from the check fails here: 10 on macOS, and 7
    // elsewhere, where the HEIC and the two scanned PDFs cannot be read.
    let want = if cfg!(target_os = "macos") { 10 } else { 7 };
    assert_eq!(expected.len(), want);
    assert_eq!(found, expected);
}
