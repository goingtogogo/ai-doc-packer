//! `aidm index <dir>... [--db <path>] [--json]`: bring the index database in line with
//! the given folders and report what changed. Output contract: `docs/cli.md`.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use aidm_core::db::{IndexDb, ReindexReport};
use aidm_core::index::IndexedFile;
use anyhow::Context;
use serde::Serialize;

/// Folder inside the platform data folder (`~/Library/Application Support` on macOS).
pub(crate) const APP_DIR_NAME: &str = "ai-doc-manager";
const DB_FILE_NAME: &str = "index.sqlite";

/// The whole `--json` document. Field names and types are part of the contract.
#[derive(Serialize)]
struct JsonOutput {
    files: Vec<JsonFile>,
    stats: JsonStats,
}

#[derive(Serialize)]
struct JsonFile {
    path: String,
    size: u64,
    /// Whole seconds since the Unix epoch. Not nanoseconds: the harness is TypeScript,
    /// and a nanosecond count does not fit in a JS number without losing precision.
    mtime: i64,
    hash: String,
}

#[derive(Serialize)]
struct JsonStats {
    scanned: usize,
    new: usize,
    changed: usize,
    unchanged: usize,
    removed: usize,
    errors: usize,
}

pub fn run(dirs: &[PathBuf], db: Option<PathBuf>, json: bool) -> anyhow::Result<()> {
    // Check the folders first, so a typo fails before any database file is created.
    let roots = canonical_roots(dirs)?;
    let db_path = match db {
        Some(path) => path,
        None => default_db_path()?,
    };
    let mut index = IndexDb::open(&db_path)
        .with_context(|| format!("cannot open index database {}", db_path.display()))?;

    let report = index.reindex(&roots).context("re-index failed")?;
    let files = index.files().context("cannot read the index")?;

    // Unreadable paths do not stop the run (the rest is still indexed), so they are
    // warnings on stderr. stdout stays clean for the JSON.
    for error in &report.errors {
        eprintln!("warning: {error}");
    }

    let stats = stats_from(&report);
    if json {
        let output = JsonOutput {
            files: files.iter().map(json_file).collect(),
            stats,
        };
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        println!(
            "Indexed {} files: {} new, {} changed, {} unchanged, {} removed, {} errors.",
            stats.scanned, stats.new, stats.changed, stats.unchanged, stats.removed, stats.errors
        );
        println!("Index: {} ({} files)", db_path.display(), files.len());
    }
    Ok(())
}

/// `index.sqlite` in the platform data folder, creating the folder if needed.
pub(crate) fn default_db_path() -> anyhow::Result<PathBuf> {
    let data_dir = dirs::data_dir().context("cannot find the app data folder; pass --db")?;
    let app_dir = data_dir.join(APP_DIR_NAME);
    std::fs::create_dir_all(&app_dir)
        .with_context(|| format!("cannot create {}", app_dir.display()))?;
    Ok(app_dir.join(DB_FILE_NAME))
}

/// Make every folder argument absolute and canonical before it reaches the index.
///
/// The database must never hold a path that only makes sense from one working folder
/// (`aidm index .` run from two places would otherwise delete each other's rows), and
/// core refuses relative roots. Overlapping roots are core's job (it skips paths it has
/// already seen in one run), so they are passed through as given.
///
/// A folder that cannot be resolved (missing, or no permission) stops the run before the
/// database is touched. Indexing the other folders without it would make the index mirror
/// a smaller set of roots and drop the missing folder's rows, e.g. on an unplugged drive.
fn canonical_roots(dirs: &[PathBuf]) -> anyhow::Result<Vec<PathBuf>> {
    let mut roots = Vec::new();
    for dir in dirs {
        let root = std::fs::canonicalize(dir)
            .with_context(|| format!("cannot use folder {}", dir.display()))?;
        roots.push(root);
    }
    Ok(roots)
}

/// `scanned` is every supported file the walk found and could read: new + changed +
/// unchanged. Files that failed are counted in `errors` instead.
fn stats_from(report: &ReindexReport) -> JsonStats {
    JsonStats {
        scanned: report.added + report.updated + report.unchanged,
        new: report.added,
        changed: report.updated,
        unchanged: report.unchanged,
        removed: report.removed,
        errors: report.errors.len(),
    }
}

fn json_file(file: &IndexedFile) -> JsonFile {
    JsonFile {
        // Paths in the index are always valid UTF-8 (the database stores them as text).
        path: file.path.to_string_lossy().into_owned(),
        size: file.size,
        mtime: unix_seconds(file.mtime),
        hash: file.hash.clone(),
    }
}

/// Seconds since the Unix epoch; negative for the (rare) file dated before 1970.
fn unix_seconds(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
        Err(before) => -i64::try_from(before.duration().as_secs()).unwrap_or(i64::MAX),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn missing_folder_is_an_error_naming_it() {
        let err = canonical_roots(&[PathBuf::from("/nope/missing-folder")]).unwrap_err();
        assert!(err.to_string().contains("/nope/missing-folder"));
    }

    #[test]
    fn relative_folder_becomes_absolute() {
        // "." always exists, so this runs without creating anything.
        let roots = canonical_roots(&[PathBuf::from(".")]).unwrap();
        assert!(roots[0].is_absolute());
    }

    #[test]
    fn unix_seconds_before_and_after_epoch() {
        assert_eq!(unix_seconds(UNIX_EPOCH + Duration::from_secs(90)), 90);
        assert_eq!(unix_seconds(UNIX_EPOCH - Duration::from_secs(90)), -90);
    }
}
