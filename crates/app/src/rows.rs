//! What the file list shows for each indexed file, plus filtering and selection.
//!
//! Kept free of GPUI types so it can be unit-tested without opening a window.

use std::path::{Path, PathBuf};

use aidm_core::classify::Classification;
use aidm_core::index::IndexedFile;
use aidm_core::types::{DocType, DocumentFields};

/// How sure the classifier was, as the colour of the dot in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confidence {
    High,
    Medium,
    Low,
    /// No classification stored for this file yet.
    Unclassified,
}

/// At or above this the dot is green.
const HIGH_CONFIDENCE: f64 = 0.8;
/// At or above this (and below high) the dot is amber; below it, red.
const MEDIUM_CONFIDENCE: f64 = 0.5;

/// One line in the file list.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub name: String,
    /// "bank statement", or "—" when the file is not classified yet.
    pub doc_type: String,
    /// `YYYY-MM-DD`, or "—" when there is no date to show.
    pub key_date: String,
    pub confidence: Confidence,
    /// The file's folder, with the home folder shown as `~`.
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
    let name = file
        .path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let folder = file
        .path
        .parent()
        .map(|parent| short_folder(parent, home))
        .unwrap_or_default();

    let (doc_type, key_date, confidence) = match classification {
        Some(c) => (
            type_label(c.fields.doc_type),
            key_date(&c.fields).unwrap_or_else(|| "—".to_string()),
            confidence_of(c.fields.confidence),
        ),
        None => ("—".to_string(), "—".to_string(), Confidence::Unclassified),
    };

    let search_text = format!("{name}\n{doc_type}\n{folder}").to_lowercase();
    Row {
        name,
        doc_type,
        key_date,
        confidence,
        folder,
        path: file.path.clone(),
        search_text,
    }
}

/// "bank_statement" -> "bank statement": readable without a separate label table.
fn type_label(doc_type: DocType) -> String {
    doc_type.as_str().replace('_', " ")
}

/// The one date worth a column (spec §6: issue/expiry/period). For identity documents
/// that is when they expire; for statements and payslips the end of the period they
/// cover; otherwise the issue date. Falls back to whichever date the document has.
pub fn key_date(fields: &DocumentFields) -> Option<String> {
    let expires = matches!(
        fields.doc_type,
        DocType::Passport | DocType::DrivingLicence | DocType::Evisa | DocType::Brp
    );
    let preferred = if expires {
        [fields.expiry_date, fields.issue_date, fields.period_end]
    } else {
        [fields.period_end, fields.issue_date, fields.expiry_date]
    };
    preferred
        .into_iter()
        .flatten()
        .next()
        .map(|d| d.to_string())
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
    use chrono::NaiveDate;
    use std::path::PathBuf;
    use std::time::SystemTime;

    fn file(path: &str) -> IndexedFile {
        IndexedFile {
            path: PathBuf::from(path),
            size: 1,
            mtime: SystemTime::UNIX_EPOCH,
            hash: "0".repeat(64),
        }
    }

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
        }
    }

    #[test]
    fn unclassified_file_shows_name_folder_and_dashes() {
        let row = make_row(&file("/Users/alex/Docs/scan.pdf"), None, None);
        assert_eq!(row.name, "scan.pdf");
        assert_eq!(row.folder, "/Users/alex/Docs");
        assert_eq!(row.doc_type, "—");
        assert_eq!(row.key_date, "—");
        assert_eq!(row.confidence, Confidence::Unclassified);
    }

    #[test]
    fn classified_file_shows_type_date_and_confidence() {
        let mut f = fields(DocType::BankStatement, 0.9);
        f.period_end = date("2026-10-31");
        let row = make_row(&file("/d/statement.pdf"), Some(&classified(f)), None);
        assert_eq!(row.doc_type, "bank statement");
        assert_eq!(row.key_date, "2026-10-31");
        assert_eq!(row.confidence, Confidence::High);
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
    fn identity_documents_show_the_expiry_date() {
        let mut f = fields(DocType::Passport, 0.9);
        f.issue_date = date("2020-01-01");
        f.expiry_date = date("2030-01-01");
        assert_eq!(key_date(&f).as_deref(), Some("2030-01-01"));
    }

    #[test]
    fn statements_show_the_period_end_then_the_issue_date() {
        let mut f = fields(DocType::Payslip, 0.9);
        f.issue_date = date("2026-11-28");
        assert_eq!(key_date(&f).as_deref(), Some("2026-11-28"));
        f.period_end = date("2026-11-30");
        assert_eq!(key_date(&f).as_deref(), Some("2026-11-30"));
    }

    #[test]
    fn a_document_with_no_dates_has_no_key_date() {
        assert_eq!(key_date(&fields(DocType::Passport, 0.9)), None);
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
}
