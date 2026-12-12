//! Duplicates (spec §4 Flow C), no model. Near duplicates must agree on type, person and
//! key date: two months of payslips share more words than a payslip and its scan.

use std::collections::BTreeSet;
use std::path::PathBuf;

use chrono::NaiveDate;

use crate::db::{DbError, IndexDb};
use crate::extract::{Page, extraction_version};
use crate::types::{DocType, DocumentFields};

/// The smallest word overlap (see `text_overlap`) for a near duplicate. On v1 the true
/// pairs found score 0.921 to 0.972; another person's copy of a template at most 0.897.
pub const NEAR_TEXT_OVERLAP: f64 = 0.92;

/// One file as the duplicate finder sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct DupeCandidate {
    pub path: PathBuf,
    /// BLAKE3 hash from the index.
    pub hash: String,
    /// The classification, or `None` if the file has none yet. Such a file can only be
    /// an exact duplicate.
    pub fields: Option<DocumentFields>,
    /// The extracted text, all pages. Empty if there is none.
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplicateKind {
    Exact,
    Near,
}

impl DuplicateKind {
    /// The name used in JSON output and the eval dataset.
    pub fn as_str(self) -> &'static str {
        match self {
            DuplicateKind::Exact => "exact",
            DuplicateKind::Near => "near",
        }
    }
}

/// Two files holding one document, `first` sorting before `second`. Which is the
/// original is for the caller to decide.
#[derive(Debug, Clone, PartialEq)]
pub struct DuplicatePair {
    pub first: PathBuf,
    pub second: PathBuf,
    pub kind: DuplicateKind,
    /// The word overlap of the two texts, for a near pair. `None` for an exact pair:
    /// the bytes are the same, so there is nothing to measure.
    pub overlap: Option<f64>,
}

/// Every duplicate pair among `files`, sorted by path. A file may be in several pairs:
/// a scan of a statement that was also downloaded twice pairs with both downloads.
pub fn find_duplicates(files: &[DupeCandidate]) -> Vec<DuplicatePair> {
    // Sorted by path first, so the output order never depends on the caller's order.
    let mut sorted: Vec<&DupeCandidate> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));

    // Every pair is compared. A user's admin folder holds hundreds of files, not
    // millions, and the field check rejects most pairs before the texts are read.
    let mut pairs = Vec::new();
    for (i, a) in sorted.iter().enumerate() {
        for b in &sorted[i + 1..] {
            if let Some(pair) = compare(a, b) {
                pairs.push(pair);
            }
        }
    }
    pairs
}

fn compare(a: &DupeCandidate, b: &DupeCandidate) -> Option<DuplicatePair> {
    if a.hash == b.hash {
        return Some(DuplicatePair {
            first: a.path.clone(),
            second: b.path.clone(),
            kind: DuplicateKind::Exact,
            overlap: None,
        });
    }
    let (Some(fields_a), Some(fields_b)) = (&a.fields, &b.fields) else {
        return None;
    };
    let overlap = near_duplicate(fields_a, &a.text, fields_b, &b.text)?;
    Some(DuplicatePair {
        first: a.path.clone(),
        second: b.path.clone(),
        kind: DuplicateKind::Near,
        overlap: Some(overlap),
    })
}

/// The word overlap if two files hold the same document. A missing field means "not a
/// duplicate": the heuristic fills only the type, and two such payslips aren't one.
pub fn near_duplicate(
    a: &DocumentFields,
    a_text: &str,
    b: &DocumentFields,
    b_text: &str,
) -> Option<f64> {
    if a.doc_type != b.doc_type || a.doc_type == DocType::Other {
        return None;
    }

    let (Some(name_a), Some(name_b)) = (&a.person_name, &b.person_name) else {
        return None;
    };
    if name_words(name_a) != name_words(name_b) {
        return None;
    }

    let (Some(date_a), Some(date_b)) = (key_date(a), key_date(b)) else {
        return None;
    };
    if date_a != date_b {
        return None;
    }

    // Dates on both sides must agree; a photo may hide one. A periodic document's issue
    // date is left out: the period decides, and a scan's print date is easy to misread.
    let mut other_dates = vec![
        (a.expiry_date, b.expiry_date),
        (a.period_start, b.period_start),
        (a.period_end, b.period_end),
    ];
    if !keys_on_period(a.doc_type) {
        other_dates.push((readable_issue_date(a), readable_issue_date(b)));
    }
    for (x, y) in other_dates {
        if let (Some(x), Some(y)) = (x, y)
            && x != y
        {
            return None;
        }
    }

    let overlap = text_overlap(a_text, b_text);
    if overlap >= NEAR_TEXT_OVERLAP {
        Some(overlap)
    } else {
        None
    }
}

/// The date that tells two documents of one type apart: the period, the expiry, or the
/// issue date.
fn key_date(fields: &DocumentFields) -> Option<NaiveDate> {
    match fields.doc_type {
        DocType::Payslip
        | DocType::BankStatement
        | DocType::UtilityBill
        | DocType::CouncilTaxBill
        | DocType::P60
        | DocType::P45 => fields.period_end,
        DocType::Passport
        | DocType::DrivingLicence
        | DocType::Evisa
        | DocType::Brp
        | DocType::RightToRent => fields.expiry_date,
        DocType::TenancyAgreement | DocType::EmploymentLetter => fields.issue_date,
        DocType::Receipt | DocType::Other => None,
    }
}

/// The issue date, or `None` if it falls after the expiry date: that is a misread (v1: a
/// photo of a licence issued 2023 read as 2033), so it can't tell two copies apart.
fn readable_issue_date(fields: &DocumentFields) -> Option<NaiveDate> {
    match (fields.issue_date, fields.expiry_date) {
        (Some(issued), Some(expires)) if issued > expires => None,
        (issued, _) => issued,
    }
}

/// Documents issued for a period (every month or year): the period end tells them apart.
fn keys_on_period(doc_type: DocType) -> bool {
    matches!(
        doc_type,
        DocType::Payslip
            | DocType::BankStatement
            | DocType::UtilityBill
            | DocType::CouncilTaxBill
            | DocType::P60
            | DocType::P45
    )
}

/// A name as a set of lower-case words, so `JORDAN FIXTURE`, `Jordan Fixture` and the
/// P45's `FIXTURE JORDAN` all compare equal.
fn name_words(name: &str) -> BTreeSet<String> {
    words(name)
}

/// Share of the shorter text's words the other also has. Sets ignore order (a photo's
/// transcription reorders lines); the shorter text is the measure (a photo may crop).
pub fn text_overlap(a: &str, b: &str) -> f64 {
    let words_a = words(a);
    let words_b = words(b);
    let smaller = words_a.len().min(words_b.len());
    if smaller == 0 {
        return 0.0;
    }
    let shared = words_a.intersection(&words_b).count();
    shared as f64 / smaller as f64
}

/// Lower-case runs of letters and digits. `£3,500.00` becomes `3`, `500`, `00`, the same
/// on both sides whatever the punctuation.
fn words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| word.to_lowercase())
        .collect()
}

/// Every current, non-empty file with its classification and cached text, for the same
/// reasons as `IndexDb::exact_duplicates`.
pub fn candidates_from_index(db: &IndexDb) -> Result<Vec<DupeCandidate>, DbError> {
    let version = extraction_version();
    let mut candidates = Vec::new();
    for file in db.current_files()? {
        if file.size == 0 {
            continue;
        }
        let fields = db.classification(&file.hash)?.map(|c| c.fields);
        let text = match db.extraction(&file.hash, &version)? {
            Some(pages) => pages_text(&pages),
            None => String::new(),
        };
        candidates.push(DupeCandidate {
            path: file.path,
            hash: file.hash,
            fields,
            text,
        });
    }
    Ok(candidates)
}

/// All pages' text in one string. Only words are compared, so the separator does not
/// matter.
fn pages_text(pages: &[Page]) -> String {
    let mut text = String::new();
    for page in pages {
        match page {
            Page::Text(page_text)
            | Page::Transcribed {
                text: page_text, ..
            } => {
                text.push_str(page_text);
                text.push('\n');
            }
            Page::NoTextLayer => {}
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn date(text: &str) -> Option<NaiveDate> {
        Some(NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap())
    }

    fn payslip(name: &str, period_end: &str) -> DocumentFields {
        DocumentFields {
            doc_type: DocType::Payslip,
            confidence: 0.9,
            person_name: Some(name.to_string()),
            issue_date: None,
            expiry_date: None,
            period_start: None,
            period_end: date(period_end),
            issuer: Some("Example Ltd".to_string()),
            evidence: None,
        }
    }

    const PAYSLIP_TEXT: &str = "Payslip Example Ltd Employee Alex Example Pay period \
        October 2026 Basic salary £3,500.00 Net pay £2,520.00";
    // The same payslip as a photo transcribes it: other line order, other case, and the
    // footer cropped off.
    const PAYSLIP_PHOTO: &str = "PAY PERIOD: OCTOBER 2026\nPAYSLIP\nExample Ltd\n\
        Employee | Alex Example\nBasic salary | £3,500.00";

    fn candidate(
        path: &str,
        hash: &str,
        fields: Option<DocumentFields>,
        text: &str,
    ) -> DupeCandidate {
        DupeCandidate {
            path: PathBuf::from(path),
            hash: hash.to_string(),
            fields,
            text: text.to_string(),
        }
    }

    #[test]
    fn text_overlap_ignores_order_case_and_punctuation() {
        assert_eq!(text_overlap("Net pay: £2,520", "2520 NET pay £2 520"), 1.0);
        assert_eq!(text_overlap("a b c d", "a b x y"), 0.5);
    }

    #[test]
    fn text_overlap_of_empty_text_is_zero() {
        assert_eq!(text_overlap("", "anything"), 0.0);
        assert_eq!(text_overlap("  ", ""), 0.0);
    }

    #[test]
    fn a_photo_of_the_same_payslip_is_a_near_duplicate() {
        let a = payslip("Alex Example", "2026-10-31");
        let b = payslip("ALEX EXAMPLE", "2026-10-31");
        let overlap = near_duplicate(&a, PAYSLIP_TEXT, &b, PAYSLIP_PHOTO);
        assert_eq!(overlap, Some(1.0));
    }

    #[test]
    fn names_in_another_order_still_match() {
        let a = payslip("Fixture Jordan", "2026-10-31");
        let b = payslip("JORDAN FIXTURE", "2026-10-31");
        assert!(near_duplicate(&a, PAYSLIP_TEXT, &b, PAYSLIP_TEXT).is_some());
    }

    #[test]
    fn another_month_is_not_a_duplicate_even_with_the_same_text() {
        let a = payslip("Alex Example", "2026-10-31");
        let b = payslip("Alex Example", "2026-11-30");
        assert_eq!(near_duplicate(&a, PAYSLIP_TEXT, &b, PAYSLIP_TEXT), None);
    }

    #[test]
    fn another_person_is_not_a_duplicate() {
        let a = payslip("Alex Example", "2026-10-31");
        let b = payslip("Sam Example", "2026-10-31");
        assert_eq!(near_duplicate(&a, PAYSLIP_TEXT, &b, PAYSLIP_TEXT), None);
    }

    #[test]
    fn another_doc_type_is_not_a_duplicate() {
        let a = payslip("Alex Example", "2026-10-31");
        let mut b = a.clone();
        b.doc_type = DocType::BankStatement;
        assert_eq!(near_duplicate(&a, PAYSLIP_TEXT, &b, PAYSLIP_TEXT), None);
    }

    #[test]
    fn other_documents_are_never_near_duplicates() {
        let mut a = payslip("Alex Example", "2026-10-31");
        a.doc_type = DocType::Other;
        assert_eq!(near_duplicate(&a, PAYSLIP_TEXT, &a, PAYSLIP_TEXT), None);
    }

    #[test]
    fn a_missing_key_date_means_not_a_duplicate() {
        // What the heuristic classifier gives: a doc type and nothing else. Two such
        // payslips with near-identical text must not be taken for one.
        let a = payslip("Alex Example", "2026-10-31");
        let mut b = a.clone();
        b.period_end = None;
        assert_eq!(near_duplicate(&a, PAYSLIP_TEXT, &b, PAYSLIP_TEXT), None);
        assert_eq!(near_duplicate(&b, PAYSLIP_TEXT, &b, PAYSLIP_TEXT), None);
    }

    #[test]
    fn a_missing_name_means_not_a_duplicate() {
        let a = payslip("Alex Example", "2026-10-31");
        let mut b = a.clone();
        b.person_name = None;
        assert_eq!(near_duplicate(&a, PAYSLIP_TEXT, &b, PAYSLIP_TEXT), None);
    }

    #[test]
    fn a_clash_in_another_date_means_not_a_duplicate() {
        let mut a = payslip("Alex Example", "2026-10-31");
        let mut b = a.clone();
        a.period_start = date("2026-10-01");
        b.period_start = date("2026-10-02");
        assert_eq!(near_duplicate(&a, PAYSLIP_TEXT, &b, PAYSLIP_TEXT), None);
        // Missing on one side only is fine: a photo may crop it.
        b.period_start = None;
        assert!(near_duplicate(&a, PAYSLIP_TEXT, &b, PAYSLIP_TEXT).is_some());
    }

    #[test]
    fn a_misread_issue_date_on_a_periodic_document_is_ignored() {
        // v1: a scan of a payslip read as issued 2026-09-26, the PDF says 2026-09-28.
        let mut a = payslip("Alex Example", "2026-10-31");
        let mut b = a.clone();
        a.issue_date = date("2026-10-26");
        b.issue_date = date("2026-10-28");
        assert!(near_duplicate(&a, PAYSLIP_TEXT, &b, PAYSLIP_TEXT).is_some());

        // An identity document keys on expiry, so its issue date still has to agree.
        for doc in [&mut a, &mut b] {
            doc.doc_type = DocType::Passport;
            doc.expiry_date = date("2032-05-31");
        }
        assert_eq!(near_duplicate(&a, PAYSLIP_TEXT, &b, PAYSLIP_TEXT), None);
    }

    #[test]
    fn an_issue_date_after_the_expiry_date_is_ignored() {
        // v1: a photo of a driving licence read "issued 10 February 2033", the PDF says 2023.
        let mut a = payslip("Jordan Fixture", "2026-10-31");
        a.doc_type = DocType::DrivingLicence;
        a.period_end = None;
        a.expiry_date = date("2033-02-09");
        a.issue_date = date("2023-02-10");
        let mut b = a.clone();
        b.issue_date = date("2033-02-10");
        assert!(near_duplicate(&a, PAYSLIP_TEXT, &b, PAYSLIP_TEXT).is_some());

        // A possible issue date that differs still means another document.
        b.issue_date = date("2024-02-10");
        assert_eq!(near_duplicate(&a, PAYSLIP_TEXT, &b, PAYSLIP_TEXT), None);
    }

    #[test]
    fn different_text_with_the_same_fields_is_not_a_duplicate() {
        // Two banks' statements for the same month: same type, person and period.
        let a = payslip("Alex Example", "2026-10-31");
        let other = "Statement Riverside Mock Bank account 9999 opening balance closing";
        assert_eq!(near_duplicate(&a, PAYSLIP_TEXT, &a, other), None);
    }

    #[test]
    fn identity_documents_key_on_expiry_and_letters_on_issue_date() {
        let mut passport = payslip("Alex Example", "2026-10-31");
        passport.doc_type = DocType::Passport;
        passport.period_end = None;
        assert_eq!(key_date(&passport), None);
        passport.expiry_date = date("2032-05-31");
        assert_eq!(key_date(&passport), date("2032-05-31"));

        let mut letter = passport.clone();
        letter.doc_type = DocType::EmploymentLetter;
        assert_eq!(key_date(&letter), None);
        letter.issue_date = date("2026-11-20");
        assert_eq!(key_date(&letter), date("2026-11-20"));
    }

    #[test]
    fn same_hash_is_an_exact_pair_even_without_fields() {
        let files = [
            candidate("b/statement (1).pdf", "h1", None, ""),
            candidate("a/statement.pdf", "h1", None, ""),
            candidate("c/other.pdf", "h2", None, ""),
        ];
        let pairs = find_duplicates(&files);
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].kind, DuplicateKind::Exact);
        assert_eq!(pairs[0].overlap, None);
        // Sorted by path, whatever order the caller gave.
        assert_eq!(pairs[0].first, Path::new("a/statement.pdf"));
        assert_eq!(pairs[0].second, Path::new("b/statement (1).pdf"));
    }

    #[test]
    fn find_duplicates_reports_near_pairs_and_skips_unclassified_files() {
        let oct = payslip("Alex Example", "2026-10-31");
        let nov = payslip("Alex Example", "2026-11-30");
        let files = [
            candidate("payslip-10.pdf", "h1", Some(oct.clone()), PAYSLIP_TEXT),
            candidate("payslip-10.jpg", "h2", Some(oct), PAYSLIP_PHOTO),
            candidate("payslip-11.pdf", "h3", Some(nov), PAYSLIP_TEXT),
            candidate("unclassified.pdf", "h4", None, PAYSLIP_TEXT),
        ];
        let pairs = find_duplicates(&files);
        assert_eq!(pairs.len(), 1, "{pairs:?}");
        assert_eq!(pairs[0].kind, DuplicateKind::Near);
        assert_eq!(pairs[0].first, Path::new("payslip-10.jpg"));
        assert_eq!(pairs[0].second, Path::new("payslip-10.pdf"));
        assert_eq!(pairs[0].overlap, Some(1.0));
    }

    #[test]
    fn pages_text_skips_pages_with_no_text_layer() {
        let pages = [
            Page::Text("first".into()),
            Page::NoTextLayer,
            Page::Transcribed {
                text: "second".into(),
                prompt_version: "transcribe-v1".into(),
            },
        ];
        assert_eq!(pages_text(&pages), "first\nsecond\n");
    }

    #[test]
    fn kind_names_match_the_eval_dataset() {
        assert_eq!(DuplicateKind::Exact.as_str(), "exact");
        assert_eq!(DuplicateKind::Near.as_str(), "near");
    }

    #[test]
    fn empty_files_from_the_index_are_not_exact_duplicates() {
        // Every empty file has the same hash, but they are not copies of a document.
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("empty-a.pdf"), b"").unwrap();
        std::fs::write(dir.path().join("empty-b.pdf"), b"").unwrap();
        std::fs::write(dir.path().join("letter.pdf"), b"%PDF-1.4 not really").unwrap();
        let mut db = IndexDb::open_in_memory().unwrap();
        db.reindex(&[dir.path()]).unwrap();

        let candidates = candidates_from_index(&db).unwrap();
        assert_eq!(candidates.len(), 1);
        assert!(candidates[0].path.ends_with("letter.pdf"));
        assert_eq!(candidates[0].fields, None);
        assert_eq!(candidates[0].text, "");
        assert!(find_duplicates(&candidates).is_empty());
    }
}
