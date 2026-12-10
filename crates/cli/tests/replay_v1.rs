//! Replays the committed v1 recording (`evals/cassettes/v1`) over the whole v1 corpus.
//! It fails when a change to a prompt, the request or extraction changes a cassette key
//! (a replay miss), or when a replayed answer's doc type no longer matches the dataset.
//! It also builds the packs from that replay, for the owner and duplicate checks.
//! No live model is called (CLAUDE.md "Money"): `--replay` never touches the network.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

/// Files that only extract on macOS, with the exact error each gives elsewhere: HEIC needs
/// `sips`, and scanned PDF pages need CoreGraphics to render. Off macOS (the Ubuntu CI job)
/// they fail before any model call, so they are reported as errors, never as replay
/// misses. Any other error, even on these files, still fails the test.
const NO_HEIC_CONVERTER: &str = "converting images is not supported on this platform";
const NO_RENDERER: &str = "rendering PDFs is not supported on this platform";
const MACOS_ONLY: [(&str, &str); 3] = [
    ("jordan/IMG_0412.HEIC", NO_HEIC_CONVERTER),
    ("jordan/scan-2026-12-02.pdf", NO_RENDERER),
    ("priya/Scan 14.pdf", NO_RENDERER),
];

fn repo_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative)
}

/// `file` → `doc_type` from the dataset, for example `jordan/passport.pdf` → `passport`.
fn expected_doc_types() -> BTreeMap<String, String> {
    let text = fs::read_to_string(repo_path("evals/datasets/v1/documents.json")).unwrap();
    let dataset: Value = serde_json::from_str(&text).unwrap();
    dataset["documents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|doc| {
            (
                doc["file"].as_str().unwrap().to_string(),
                doc["doc_type"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// The output prints absolute paths; the dataset uses paths relative to the corpus.
fn relative_to(corpus: &Path, path: &str) -> String {
    Path::new(path)
        .strip_prefix(corpus)
        .unwrap_or_else(|_| panic!("{path} is not under the corpus"))
        .to_string_lossy()
        .into_owned()
}

/// The v1 corpus indexed and classified from the v1 cassettes, in a temp folder.
struct Replayed {
    /// Held so the folder lives as long as the test.
    _tmp: TempDir,
    /// Canonical, so it matches the absolute paths the index stores.
    corpus: PathBuf,
    db: PathBuf,
    /// HOME points into the temp folder so the app cache (converted HEIC, rendered pages)
    /// is written there, not in the real user's cache folder.
    home: PathBuf,
    /// `aidm classify --json` output.
    classify: std::process::Output,
}

fn index_and_replay() -> Replayed {
    let tmp = TempDir::new().unwrap();
    let corpus = fs::canonicalize(repo_path("fixtures/corpus/v1")).unwrap();
    let cassettes = repo_path("evals/cassettes/v1");
    let db = tmp.path().join("index.sqlite");
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();

    Command::cargo_bin("aidm")
        .unwrap()
        .env("HOME", &home)
        .arg("index")
        .arg(&corpus)
        .arg("--db")
        .arg(&db)
        .assert()
        .success();

    let output = Command::cargo_bin("aidm")
        .unwrap()
        .env("HOME", &home)
        .arg("classify")
        .arg("--db")
        .arg(&db)
        // A config that does not exist: the built-in defaults, which name the model the
        // cassettes were recorded with.
        .arg("--config")
        .arg(tmp.path().join("provider.toml"))
        .arg("--replay")
        .arg(&cassettes)
        .arg("--json")
        .output()
        .unwrap();
    Replayed {
        _tmp: tmp,
        corpus,
        db,
        home,
        classify: output,
    }
}

#[test]
fn v1_cassettes_replay_the_v1_corpus_with_no_misses() {
    let replayed = index_and_replay();
    let corpus = &replayed.corpus;
    let output = &replayed.classify;
    let stderr = String::from_utf8_lossy(&output.stderr);
    // A miss makes the run exit non-zero and says so on stderr.
    assert!(output.status.success(), "replay failed: {stderr}");
    assert!(!stderr.contains("no cassette"), "{stderr}");
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();

    let expected = expected_doc_types();
    let mut checked = 0;
    for file in result["files"].as_array().unwrap() {
        let name = relative_to(corpus, file["path"].as_str().unwrap());
        let want = expected
            .get(&name)
            .unwrap_or_else(|| panic!("{name} is not in documents.json"));
        assert_eq!(file["doc_type"].as_str().unwrap(), want, "{name}");
        // Every answer must come from a cassette, not from the heuristic fallback.
        assert_eq!(file["fallback_level"], 0, "{name}");
        checked += 1;
    }

    // (file, reason) of every per-file error.
    let errors: Vec<(String, String)> = result["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|error| {
            (
                relative_to(corpus, error["path"].as_str().unwrap()),
                error["reason"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    if cfg!(target_os = "macos") {
        assert!(errors.is_empty(), "{errors:?}");
    } else {
        for (name, reason) in &errors {
            let allowed = MACOS_ONLY
                .iter()
                .any(|(file, expected)| file == name && expected == reason);
            assert!(allowed, "{name} failed: {reason}");
        }
    }
    // Every document was either answered or is a known macOS-only file.
    assert_eq!(checked + errors.len(), expected.len());
}

/// The (file, `rejected_because`) of every rejected file in a slot, relative to the corpus.
fn rejected(corpus: &Path, slot: &Value) -> Vec<(String, String)> {
    slot["rejected"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| {
            (
                relative_to(corpus, file["path"].as_str().unwrap()),
                file["rejected_because"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// `aidm pack <pack> --owner "Priya Sampleton" --json --no-planner` on the replayed index.
fn pack_for_priya(replayed: &Replayed, pack: &str) -> Value {
    let output = Command::cargo_bin("aidm")
        .unwrap()
        .env("HOME", &replayed.home)
        .args(["pack", pack, "--as-of", "2026-12-10"])
        .args(["--owner", "Priya Sampleton", "--json", "--no-planner"])
        .arg("--packs-dir")
        .arg(repo_path("packs"))
        .arg("--db")
        .arg(&replayed.db)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    serde_json::from_slice(&output.stdout).unwrap()
}

/// The requirement with this id.
fn slot<'a>(out: &'a Value, id: &str) -> &'a Value {
    out["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap_or_else(|| panic!("no requirement {id}"))
}

/// The chosen files of a slot, relative to the corpus.
fn chosen(corpus: &Path, slot: &Value) -> Vec<String> {
    slot["chosen"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| relative_to(corpus, f["path"].as_str().unwrap()))
        .collect()
}

fn pair(name: &str, code: &str) -> (String, String) {
    (name.to_string(), code.to_string())
}

/// The corpus has two people's documents and re-downloaded `(1)` copies. Built for
/// Priya, a pack must take none of Jordan's files and no content twice. The checks hold
/// on every platform: off macOS a few files are not classified, so exact lists differ.
#[test]
fn v1_packs_for_priya_take_none_of_jordans_files_and_no_file_twice() {
    let replayed = index_and_replay();
    assert!(replayed.classify.status.success());
    let corpus = &replayed.corpus;

    for pack in ["uk-visa", "rental"] {
        let out = pack_for_priya(&replayed, pack);
        let mut hashes = HashSet::new();
        for slot in out["requirements"].as_array().unwrap() {
            for file in slot["chosen"].as_array().unwrap() {
                let name = relative_to(corpus, file["path"].as_str().unwrap());
                assert!(name.starts_with("priya/"), "{pack}: chose {name}");
                let hash = file["hash"].as_str().unwrap();
                assert!(hashes.insert(hash.to_string()), "{pack}: {name} twice");
            }
            // Each of Jordan's files is rejected as someone else's, or as a copy of one.
            for (name, code) in rejected(corpus, slot) {
                if name.starts_with("jordan/") {
                    assert!(
                        code == "other_person" || code == "duplicate",
                        "{name}: {code}"
                    );
                }
            }
        }

        let statements = rejected(corpus, slot(&out, "bank_statements"));
        // Filed in Jordan's folder but in another name: the name decides, not the folder.
        assert!(statements.contains(&pair("jordan/statement-2026-11.pdf", "other_person")));
        // The re-downloaded ` (1)` copy is the duplicate, though it sorts first.
        assert!(statements.contains(&pair("jordan/bank-statement-2026-10 (1).pdf", "duplicate")));
        // A phone photo of the November statement: the PDF is kept, though the photo's
        // name sorts first (capitals before lower case).
        assert!(statements.contains(&pair("priya/WhatsApp Image 2026-12-01.jpg", "duplicate")));
        assert!(
            chosen(corpus, slot(&out, "bank_statements"))
                .contains(&"priya/bank-statement-2026-11.pdf".to_string())
        );
    }

    // A scan of the September payslip. It is only read on macOS (CoreGraphics).
    if cfg!(target_os = "macos") {
        let out = pack_for_priya(&replayed, "uk-visa");
        let payslips = slot(&out, "payslips");
        assert!(rejected(corpus, payslips).contains(&pair("priya/Scan 14.pdf", "duplicate")));
        assert!(chosen(corpus, payslips).contains(&"priya/payslip-2026-09.pdf".to_string()));
    }

    // Priya's re-downloaded P60: the plain name is chosen, the ` (1)` copy rejected.
    let out = pack_for_priya(&replayed, "uk-visa");
    let p60 = slot(&out, "p60");
    assert_eq!(p60["status"], "ok");
    let chosen: Vec<String> = p60["chosen"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| relative_to(corpus, f["path"].as_str().unwrap()))
        .collect();
    assert_eq!(chosen, ["priya/p60-2025-26.pdf"]);
    assert!(rejected(corpus, p60).contains(&pair("priya/p60-2025-26 (1).pdf", "duplicate")));
}

/// An unordered pair of corpus-relative files and its kind, so `first`/`second` order
/// does not matter when comparing with the dataset's `original`/`copy`.
fn dupe_pair(a: &str, b: &str, kind: &str) -> (String, String, String) {
    let (low, high) = if a <= b { (a, b) } else { (b, a) };
    (low.to_string(), high.to_string(), kind.to_string())
}

/// `aidm dupes --json` on the replayed index finds exactly the pairs in
/// `evals/datasets/v1/duplicates.json`: none missed, none extra. Off macOS the three
/// `MACOS_ONLY` files are not classified, so their pairs are left out of the expected set.
#[test]
fn v1_dupes_find_exactly_the_dataset_pairs() {
    let replayed = index_and_replay();
    assert!(replayed.classify.status.success());
    let corpus = &replayed.corpus;

    let output = Command::cargo_bin("aidm")
        .unwrap()
        .env("HOME", &replayed.home)
        .args(["dupes", "--json", "--db"])
        .arg(&replayed.db)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let out: Value = serde_json::from_slice(&output.stdout).unwrap();

    let macos_only: Vec<&str> = MACOS_ONLY.iter().map(|(file, _)| *file).collect();
    let text = fs::read_to_string(repo_path("evals/datasets/v1/duplicates.json")).unwrap();
    let dataset: Value = serde_json::from_str(&text).unwrap();
    let mut expected = BTreeSet::new();
    for group in dataset["groups"].as_array().unwrap() {
        let original = group["original"].as_str().unwrap();
        for copy in group["copies"].as_array().unwrap() {
            let file = copy["file"].as_str().unwrap();
            let skip = !cfg!(target_os = "macos")
                && (macos_only.contains(&original) || macos_only.contains(&file));
            if !skip {
                expected.insert(dupe_pair(original, file, copy["kind"].as_str().unwrap()));
            }
        }
    }

    let mut found = BTreeSet::new();
    for group in out["groups"].as_array().unwrap() {
        let files: Vec<&str> = group["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f.as_str().unwrap())
            .collect();
        let mut sorted = files.clone();
        sorted.sort();
        assert_eq!(files, sorted, "files in a group are sorted by path");
        for pair in group["pairs"].as_array().unwrap() {
            let first = pair["first"].as_str().unwrap();
            let second = pair["second"].as_str().unwrap();
            assert!(first < second, "{first} sorts before {second}");
            assert!(files.contains(&first) && files.contains(&second));
            let kind = pair["kind"].as_str().unwrap();
            match kind {
                "exact" => assert!(pair["overlap"].is_null()),
                "near" => {
                    let overlap = pair["overlap"].as_f64().unwrap();
                    assert!((0.92..=1.0).contains(&overlap), "{overlap}");
                }
                other => panic!("unknown kind {other}"),
            }
            found.insert(dupe_pair(
                &relative_to(corpus, first),
                &relative_to(corpus, second),
                kind,
            ));
        }
    }
    assert_eq!(found, expected);

    // Every pair in the v1 dataset is its own group of two.
    let stats = &out["stats"];
    assert_eq!(stats["groups"], expected.len());
    assert_eq!(stats["exact_pairs"], 2);
    assert_eq!(
        stats["near_pairs"].as_u64().unwrap() as usize,
        expected.len() - 2
    );
    let files = stats["files"].as_u64().unwrap();
    assert!(files > 0, "{stats}");
    // Off macOS the three macOS-only files have no classification.
    let unclassified = if cfg!(target_os = "macos") { 0 } else { 3 };
    assert_eq!(stats["unclassified_files"], unclassified);
}
