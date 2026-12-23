//! What the file list shows for each indexed file, plus filtering and selection. No GPUI
//! types, so it unit-tests without a window.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Local, NaiveDate};
use doc_packer_core::classify::Classification;
use doc_packer_core::index::{IndexedFile, file_name};
use doc_packer_core::types::DocType;

/// How sure the classifier was. Only `Low` shows in the list, as a "check this" dot after
/// the type; `High` and `Medium` look the same there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confidence {
    High,
    Medium,
    Low,
    /// The user picked the type by hand: no dot, since there is nothing to check.
    ByHand,
    /// No classification stored for this file yet.
    Unclassified,
}

/// At or above this a classification counts as `High`.
const HIGH_CONFIDENCE: f64 = 0.8;
/// Below this a classification is `Low`, and its type gets a "check this" dot.
const MEDIUM_CONFIDENCE: f64 = 0.5;

/// The type column's text for a file not classified yet.
pub const UNCLASSIFIED: &str = "—";

/// What a document is about, for its tag's colour: five calm colours instead of one per
/// type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagGroup {
    Identity,
    Money,
    Home,
    Receipt,
    Other,
}

impl TagGroup {
    pub fn of(doc_type: DocType) -> TagGroup {
        match doc_type {
            DocType::Passport
            | DocType::DrivingLicence
            | DocType::Evisa
            | DocType::Brp
            | DocType::RightToRent => TagGroup::Identity,
            DocType::P60
            | DocType::P45
            | DocType::Payslip
            | DocType::BankStatement
            | DocType::EmploymentLetter => TagGroup::Money,
            DocType::UtilityBill | DocType::CouncilTaxBill | DocType::TenancyAgreement => {
                TagGroup::Home
            }
            DocType::Receipt => TagGroup::Receipt,
            DocType::Other => TagGroup::Other,
        }
    }
}

/// One line in the file list.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub name: String,
    /// "bank statement", or "—" when the file is not classified yet.
    pub doc_type: String,
    pub tag_group: TagGroup,
    /// The type behind `doc_type`, so the tag's menu can tick it; `None` when unclassified.
    pub type_id: Option<DocType>,
    /// When the file was last changed (its mtime in the index), e.g. "Dec 15, 2025". The
    /// document's own dates are in the Plan card and in answers, not in the list.
    pub modified: String,
    /// The time behind `modified`, to sort by.
    pub mtime: SystemTime,
    /// "312 KB" or "1.4 MB": the size stored in the index.
    pub size: String,
    pub confidence: Confidence,
    /// The file's folder, with the home folder shown as `~`. Not a column any more (the
    /// tree shows it), but still searched, so "rent" finds everything in a rent folder.
    pub folder: String,
    /// The full path, so a status line can count the files under one added folder.
    pub path: PathBuf,
    /// Name, type and folder in lower case, so filtering does not redo it on every key.
    search_text: String,
}

/// Builds the row for one indexed file and its stored classification (if any).
pub fn make_row(
    file: &IndexedFile,
    classification: Option<&Classification>,
    home: Option<&Path>,
) -> Row {
    let name = file_name(&file.path);
    let folder = file
        .path
        .parent()
        .map(|parent| short_folder(parent, home))
        .unwrap_or_default();

    let (doc_type, tag_group, confidence) = match classification {
        Some(c) if c.by_hand => (
            type_label(c.fields.doc_type),
            TagGroup::of(c.fields.doc_type),
            Confidence::ByHand,
        ),
        Some(c) => (
            type_label(c.fields.doc_type),
            TagGroup::of(c.fields.doc_type),
            confidence_of(c.fields.confidence),
        ),
        None => (
            UNCLASSIFIED.to_string(),
            TagGroup::Other,
            Confidence::Unclassified,
        ),
    };
    let modified = date_label(DateTime::<Local>::from(file.mtime).date_naive());

    let search_text = format!("{name}\n{doc_type}\n{folder}").to_lowercase();
    Row {
        name,
        doc_type,
        tag_group,
        type_id: classification.map(|c| c.fields.doc_type),
        modified,
        mtime: file.mtime,
        size: size_label(file.size),
        confidence,
        folder,
        path: file.path.clone(),
        search_text,
    }
}

/// "bank_statement" -> "bank statement": readable without a separate label table.
pub fn type_label(doc_type: DocType) -> String {
    doc_type.as_str().replace('_', " ")
}

/// What the list calls a group of files with one label; `None` is the unlabelled ones.
pub fn type_heading(doc_type: Option<DocType>) -> String {
    doc_type.map_or_else(|| "not labelled".to_string(), type_label)
}

/// "Dec 15, 2025": easier to read at a glance than 2025-12-15. Core's, so answers match.
pub fn date_label(date: NaiveDate) -> String {
    doc_packer_core::agent::date_label(date)
}

/// "312 KB", "1.4 MB": 1000 per step like Finder, so sizes match what the user sees there.
/// KB is whole; a non-empty file never shows "0 KB".
pub fn size_label(bytes: u64) -> String {
    const KB: f64 = 1000.0;
    const MB: f64 = 1000.0 * KB;
    const GB: f64 = 1000.0 * MB;
    let b = bytes as f64;
    // Thresholds are just below each unit, so 999,999 bytes shows as "1.0 MB", not "1000 KB".
    if b < 999.5 * KB {
        let kb = (b / KB).round().max(if bytes > 0 { 1.0 } else { 0.0 });
        format!("{kb:.0} KB")
    } else if b < 999.95 * MB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.1} GB", b / GB)
    }
}

pub fn confidence_of(confidence: f64) -> Confidence {
    if confidence >= HIGH_CONFIDENCE {
        Confidence::High
    } else if confidence >= MEDIUM_CONFIDENCE {
        Confidence::Medium
    } else {
        Confidence::Low
    }
}

/// `folder` with the home folder replaced by `~`, so the column stays short.
pub fn short_folder(folder: &Path, home: Option<&Path>) -> String {
    if let Some(home) = home
        && let Ok(rest) = folder.strip_prefix(home)
    {
        if rest.as_os_str().is_empty() {
            return "~".to_string();
        }
        return format!("~/{}", rest.display());
    }
    folder.display().to_string()
}

/// Indexes of the rows whose name, type or folder contains every word of `query`,
/// ignoring case. An empty query keeps every row.
pub fn filter_rows(rows: &[Row], query: &str) -> Vec<usize> {
    let query = query.to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    rows.iter()
        .enumerate()
        .filter(|(_, row)| words.iter().all(|word| row.search_text.contains(word)))
        .map(|(ix, _)| ix)
        .collect()
}

/// Counts how often the list was replaced. A background read takes a tag when it starts
/// and is applied only if no newer list arrived meanwhile (results can finish out of order).
#[derive(Debug, Default)]
pub struct ListGeneration(u64);

impl ListGeneration {
    /// Starts a new generation and returns its tag.
    pub fn next(&mut self) -> u64 {
        self.0 += 1;
        self.0
    }

    pub fn is_current(&self, tag: u64) -> bool {
        self.0 == tag
    }
}

/// Index of the row below `current`, stopping at the last row.
/// Returns `None` only for an empty list. With nothing selected yet, picks the first row.
pub fn select_next(current: Option<usize>, len: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    match current {
        None => Some(0),
        Some(i) => Some((i + 1).min(len - 1)),
    }
}

/// Index of the row above `current`, stopping at the first row.
/// Returns `None` only for an empty list. With nothing selected yet, picks the first row.
pub fn select_prev(current: Option<usize>, len: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    match current {
        None => Some(0),
        // Also pulls a stale index back inside the list if the list got shorter.
        Some(i) => Some(i.saturating_sub(1).min(len - 1)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> IndexedFile {
        IndexedFile {
            path: PathBuf::from(path),
            size: 312_000,
            mtime: SystemTime::UNIX_EPOCH,
            hash: "0".repeat(64),
        }
    }

    use doc_packer_core::types::DocumentFields;

    fn fields(doc_type: DocType, confidence: f64) -> DocumentFields {
        DocumentFields {
            doc_type,
            confidence,
            person_name: None,
            issue_date: None,
            expiry_date: None,
            period_start: None,
            period_end: None,
            issuer: None,
            evidence: None,
        }
    }

    fn date(text: &str) -> Option<NaiveDate> {
        Some(text.parse().unwrap())
    }

    fn classified(fields: DocumentFields) -> Classification {
        Classification {
            fields,
            fallback_level: 3,
            model: "heuristic".into(),
            prompt_version: None,
            by_hand: false,
        }
    }

    #[test]
    fn unclassified_file_shows_name_folder_and_dashes() {
        let row = make_row(&file("/Users/alex/Docs/scan.pdf"), None, None);
        assert_eq!(row.name, "scan.pdf");
        assert_eq!(row.folder, "/Users/alex/Docs");
        assert_eq!(row.doc_type, "—");
        assert_eq!(row.size, "312 KB");
        assert_eq!(row.confidence, Confidence::Unclassified);
    }

    #[test]
    fn classified_file_shows_type_and_confidence() {
        let mut f = fields(DocType::BankStatement, 0.9);
        f.period_end = date("2026-10-31");
        let row = make_row(&file("/d/statement.pdf"), Some(&classified(f)), None);
        assert_eq!(row.doc_type, "bank statement");
        assert_eq!(row.confidence, Confidence::High);
    }

    #[test]
    fn a_type_set_by_hand_shows_with_no_confidence_dot() {
        let mut c = classified(fields(DocType::BankStatement, 0.3));
        c.by_hand = true;
        let row = make_row(&file("/d/statement.pdf"), Some(&c), None);
        assert_eq!(row.doc_type, "bank statement");
        assert_eq!(row.type_id, Some(DocType::BankStatement));
        assert_eq!(row.confidence, Confidence::ByHand);
    }

    #[test]
    fn the_date_column_is_the_files_last_modified_day_not_the_documents_date() {
        let mut f = fields(DocType::Passport, 0.9);
        f.expiry_date = date("2030-01-01");
        let mut changed = file("/d/passport.pdf");
        // Midday UTC, so the local day is the same in every time zone the tests run in.
        changed.mtime = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_765_800_000);
        let row = make_row(&changed, Some(&classified(f)), None);
        assert_eq!(row.modified, "Dec 15, 2025");
    }

    #[test]
    fn home_folder_is_shown_as_tilde() {
        let home = Path::new("/Users/alex");
        let row = make_row(&file("/Users/alex/Docs/a.pdf"), None, Some(home));
        assert_eq!(row.folder, "~/Docs");
        let row = make_row(&file("/Users/alex/a.pdf"), None, Some(home));
        assert_eq!(row.folder, "~");
        // Only a whole-folder prefix counts: /Users/alexandra is not under /Users/alex.
        let row = make_row(&file("/Users/alexandra/a.pdf"), None, Some(home));
        assert_eq!(row.folder, "/Users/alexandra");
    }

    #[test]
    fn dates_read_as_short_month_day_year() {
        assert_eq!(date_label("2025-12-15".parse().unwrap()), "Dec 15, 2025");
        assert_eq!(date_label("2026-03-05".parse().unwrap()), "Mar 5, 2026");
    }

    #[test]
    fn sizes_use_kb_mb_or_gb() {
        assert_eq!(size_label(0), "0 KB");
        // A tiny file is still something, so it never reads as empty.
        assert_eq!(size_label(120), "1 KB");
        assert_eq!(size_label(312_000), "312 KB");
        assert_eq!(size_label(312_499), "312 KB");
        // Just under 1 MB rounds up to the next unit, not to "1000 KB".
        assert_eq!(size_label(999_700), "1.0 MB");
        assert_eq!(size_label(1_400_000), "1.4 MB");
        assert_eq!(size_label(999_990_000), "1.0 GB");
        assert_eq!(size_label(2_345_000_000), "2.3 GB");
    }

    #[test]
    fn confidence_dot_thresholds() {
        assert_eq!(confidence_of(1.0), Confidence::High);
        assert_eq!(confidence_of(0.8), Confidence::High);
        assert_eq!(confidence_of(0.79), Confidence::Medium);
        assert_eq!(confidence_of(0.5), Confidence::Medium);
        assert_eq!(confidence_of(0.49), Confidence::Low);
        assert_eq!(confidence_of(0.0), Confidence::Low);
    }

    #[test]
    fn filter_matches_name_type_and_folder_ignoring_case() {
        let mut f = fields(DocType::BankStatement, 0.9);
        f.period_end = date("2026-10-31");
        let rows = vec![
            make_row(&file("/d/Passport-scan.pdf"), None, None),
            make_row(&file("/d/x.pdf"), Some(&classified(f)), None),
            make_row(&file("/rent/lease.pdf"), None, None),
        ];

        assert_eq!(filter_rows(&rows, ""), vec![0, 1, 2]);
        assert_eq!(filter_rows(&rows, "PASSPORT"), vec![0]);
        assert_eq!(filter_rows(&rows, "bank"), vec![1]);
        assert_eq!(filter_rows(&rows, "rent"), vec![2]);
        // Every word must match, in any column.
        assert_eq!(filter_rows(&rows, "bank x.pdf"), vec![1]);
        assert!(filter_rows(&rows, "bank lease").is_empty());
    }

    #[test]
    fn a_read_is_stale_once_a_newer_list_arrived() {
        let mut generation = ListGeneration::default();
        let startup_read = generation.next();
        assert!(generation.is_current(startup_read));

        // An index run finishes before the start-up read comes back.
        generation.next();

        assert!(!generation.is_current(startup_read));
    }

    #[test]
    fn next_moves_down_and_stops_at_last_row() {
        assert_eq!(select_next(None, 3), Some(0));
        assert_eq!(select_next(Some(0), 3), Some(1));
        assert_eq!(select_next(Some(2), 3), Some(2));
    }

    #[test]
    fn prev_moves_up_and_stops_at_first_row() {
        assert_eq!(select_prev(None, 3), Some(0));
        assert_eq!(select_prev(Some(2), 3), Some(1));
        assert_eq!(select_prev(Some(0), 3), Some(0));
    }

    #[test]
    fn empty_list_has_no_selection() {
        assert_eq!(select_next(None, 0), None);
        assert_eq!(select_next(Some(5), 0), None);
        assert_eq!(select_prev(None, 0), None);
        assert_eq!(select_prev(Some(5), 0), None);
    }

    #[test]
    fn stale_index_is_pulled_back_into_range() {
        assert_eq!(select_next(Some(10), 3), Some(2));
        assert_eq!(select_prev(Some(10), 3), Some(2));
    }

    #[test]
    fn every_type_has_a_tag_group() {
        assert_eq!(TagGroup::of(DocType::Passport), TagGroup::Identity);
        assert_eq!(TagGroup::of(DocType::BankStatement), TagGroup::Money);
        assert_eq!(TagGroup::of(DocType::TenancyAgreement), TagGroup::Home);
        assert_eq!(TagGroup::of(DocType::Receipt), TagGroup::Receipt);
        assert_eq!(TagGroup::of(DocType::Other), TagGroup::Other);
    }
}
