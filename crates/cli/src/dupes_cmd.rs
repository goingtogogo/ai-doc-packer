//! `aidm dupes [--db <path>] [--json]`: list groups of exact and near-duplicate files
//! in the index (spec §4 Flow C). Read-only: no file is touched and no model is called.
//! Output contract: `docs/cli.md`.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use aidm_core::db::IndexDb;
use aidm_core::dupes::{DuplicateKind, DuplicatePair, candidates_from_index, find_duplicates};
use anyhow::{Context, bail};
use serde::Serialize;

use crate::index_cmd::default_db_path;

/// The whole `--json` document. Field names and types are part of the contract.
#[derive(Serialize)]
struct JsonOutput {
    groups: Vec<JsonGroup>,
    stats: JsonStats,
}

/// Files that all hold one document, linked by the pairs below.
#[derive(Serialize)]
struct JsonGroup {
    /// Every file in the group, sorted by path.
    files: Vec<String>,
    /// Every duplicate pair inside the group. The evals score pairs, not groups.
    pairs: Vec<JsonPair>,
}

/// Spelled out (not core's type) so a rename in core cannot silently change the contract.
#[derive(Serialize)]
struct JsonPair {
    /// `first` sorts before `second` by path. Neither is "the original".
    first: String,
    second: String,
    /// `exact` or `near`.
    kind: &'static str,
    /// Word overlap of the two texts, 0 to 1, for a near pair; `null` for an exact one.
    overlap: Option<f64>,
}

#[derive(Serialize)]
struct JsonStats {
    /// Current, non-empty files that were compared.
    files: usize,
    groups: usize,
    exact_pairs: usize,
    near_pairs: usize,
    /// Distinct files (by hash) with no stored classification: they can only be found
    /// as exact duplicates.
    unclassified_files: usize,
}

pub fn run(db: Option<PathBuf>, json: bool) -> anyhow::Result<()> {
    let db_path = match db {
        Some(path) => path,
        None => default_db_path()?,
    };
    // Opening a missing file would create an empty index: this command must not write.
    if !db_path.exists() {
        bail!(
            "no index database at {}; run `aidm index` first",
            db_path.display()
        );
    }
    let db = IndexDb::open(&db_path)
        .with_context(|| format!("cannot open index database {}", db_path.display()))?;

    let candidates = candidates_from_index(&db).context("cannot read the index")?;
    let unclassified: HashSet<&str> = candidates
        .iter()
        .filter(|c| c.fields.is_none())
        .map(|c| c.hash.as_str())
        .collect();
    let classified = candidates.iter().any(|c| c.fields.is_some());
    if !candidates.is_empty() && !classified {
        eprintln!(
            "warning: no classified files, so only exact duplicates can be found; \
             run `aidm classify` first"
        );
    }

    let pairs = find_duplicates(&candidates);
    let exact_pairs = pairs
        .iter()
        .filter(|p| p.kind == DuplicateKind::Exact)
        .count();
    let groups: Vec<JsonGroup> = group_pairs(&pairs)
        .into_iter()
        .map(|(files, pairs)| JsonGroup {
            files: files.iter().map(|p| path_text(p)).collect(),
            pairs: pairs.into_iter().map(json_pair).collect(),
        })
        .collect();

    let output = JsonOutput {
        stats: JsonStats {
            files: candidates.len(),
            groups: groups.len(),
            exact_pairs,
            near_pairs: pairs.len() - exact_pairs,
            unclassified_files: unclassified.len(),
        },
        groups,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        print_summary(&output);
    }
    Ok(())
}

/// Joins pairs that share a file into one group, so a scan that pairs with both copies
/// of a re-downloaded PDF gives one group of three files, not two groups. Files are
/// sorted inside a group, groups by their first file; pairs keep core's path order.
fn group_pairs(pairs: &[DuplicatePair]) -> Vec<(BTreeSet<PathBuf>, Vec<DuplicatePair>)> {
    let mut groups: Vec<(BTreeSet<PathBuf>, Vec<DuplicatePair>)> = Vec::new();
    for pair in pairs {
        // Every group this pair touches is merged into one, together with the pair.
        let mut files = BTreeSet::from([pair.first.clone(), pair.second.clone()]);
        let mut group_pairs = vec![pair.clone()];
        let mut rest = Vec::new();
        for (group_files, mut grouped) in groups {
            if group_files.contains(&pair.first) || group_files.contains(&pair.second) {
                files.extend(group_files);
                group_pairs.append(&mut grouped);
            } else {
                rest.push((group_files, grouped));
            }
        }
        rest.push((files, group_pairs));
        groups = rest;
    }
    for (_, group_pairs) in &mut groups {
        group_pairs.sort_by(|a, b| (&a.first, &a.second).cmp(&(&b.first, &b.second)));
    }
    // A group is never empty, so the first file always exists.
    groups.sort_by(|a, b| a.0.first().cmp(&b.0.first()));
    groups
}

fn json_pair(pair: DuplicatePair) -> JsonPair {
    JsonPair {
        first: path_text(&pair.first),
        second: path_text(&pair.second),
        kind: pair.kind.as_str(),
        overlap: pair.overlap,
    }
}

fn print_summary(output: &JsonOutput) {
    for group in &output.groups {
        println!("{}", group.files.join("\n  "));
        for pair in &group.pairs {
            let detail = match pair.overlap {
                Some(overlap) => format!("{}, overlap {overlap:.3}", pair.kind),
                None => pair.kind.to_string(),
            };
            println!(
                "    {} = {} ({detail})",
                file_name(&pair.first),
                file_name(&pair.second)
            );
        }
    }
    let stats = &output.stats;
    println!(
        "{} groups ({} exact pairs, {} near pairs) among {} files; {} unclassified.",
        stats.groups, stats.exact_pairs, stats.near_pairs, stats.files, stats.unclassified_files
    );
}

fn file_name(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
}

/// Paths in the index are always valid UTF-8 (the database stores them as text).
fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(first: &str, second: &str, kind: DuplicateKind) -> DuplicatePair {
        DuplicatePair {
            first: PathBuf::from(first),
            second: PathBuf::from(second),
            kind,
            overlap: match kind {
                DuplicateKind::Exact => None,
                DuplicateKind::Near => Some(0.95),
            },
        }
    }

    fn names(files: &BTreeSet<PathBuf>) -> Vec<String> {
        files.iter().map(|p| path_text(p)).collect()
    }

    #[test]
    fn no_pairs_means_no_groups() {
        assert!(group_pairs(&[]).is_empty());
    }

    #[test]
    fn pairs_sharing_a_file_join_one_group() {
        // A scan that matches both copies of a re-downloaded statement.
        let pairs = [
            pair("a.pdf", "a (1).pdf", DuplicateKind::Exact),
            pair("a (1).pdf", "scan.png", DuplicateKind::Near),
            pair("a.pdf", "scan.png", DuplicateKind::Near),
            pair("b.pdf", "b.jpg", DuplicateKind::Near),
        ];
        let groups = group_pairs(&pairs);
        assert_eq!(groups.len(), 2);
        assert_eq!(names(&groups[0].0), ["a (1).pdf", "a.pdf", "scan.png"]);
        assert_eq!(groups[0].1.len(), 3);
        assert_eq!(names(&groups[1].0), ["b.jpg", "b.pdf"]);
        assert_eq!(groups[1].1.len(), 1);
    }

    #[test]
    fn a_pair_bridging_two_groups_merges_them() {
        // The first two pairs share no file; the third links them.
        let pairs = [
            pair("a.pdf", "b.pdf", DuplicateKind::Exact),
            pair("c.pdf", "d.pdf", DuplicateKind::Exact),
            pair("b.pdf", "c.pdf", DuplicateKind::Near),
        ];
        let groups = group_pairs(&pairs);
        assert_eq!(groups.len(), 1);
        assert_eq!(names(&groups[0].0), ["a.pdf", "b.pdf", "c.pdf", "d.pdf"]);
        let firsts: Vec<String> = groups[0].1.iter().map(|p| path_text(&p.first)).collect();
        assert_eq!(firsts, ["a.pdf", "b.pdf", "c.pdf"]);
    }
}
