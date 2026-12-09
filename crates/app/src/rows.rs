//! Fake file rows and list selection for the GPUI spike.
//!
//! Kept free of GPUI types so it can be unit-tested without opening a window.
//! The rows are made up from the row number: the spike must not read any real folder.

/// One line in the file list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub name: String,
    pub doc_type: &'static str,
    pub date: String,
    pub folder: &'static str,
}

const DOC_TYPES: [&str; 6] = [
    "Passport",
    "Bank statement",
    "Payslip",
    "Utility bill",
    "Tenancy agreement",
    "P60",
];

const FOLDERS: [&str; 4] = [
    "~/Documents",
    "~/Downloads",
    "~/Desktop",
    "~/Documents/Admin",
];

/// Builds `count` synthetic rows. The same `count` always gives the same rows, so tests and
/// manual checks see a stable list.
pub fn generate_rows(count: usize) -> Vec<Row> {
    (0..count)
        .map(|i| {
            let doc_type = DOC_TYPES[i % DOC_TYPES.len()];
            // Spread dates over 2020-2025 with simple arithmetic instead of a date library:
            // day 1..=28 is valid in every month.
            let year = 2020 + (i / 7) % 6;
            let month = 1 + (i / 3) % 12;
            let day = 1 + i % 28;
            Row {
                name: format!("document_{i:05}.pdf"),
                doc_type,
                date: format!("{year:04}-{month:02}-{day:02}"),
                folder: FOLDERS[i % FOLDERS.len()],
            }
        })
        .collect()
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

    #[test]
    fn generates_requested_number_of_rows() {
        assert_eq!(generate_rows(10_000).len(), 10_000);
        assert!(generate_rows(0).is_empty());
    }

    #[test]
    fn rows_are_stable_and_filled_in() {
        let rows = generate_rows(10_000);
        assert_eq!(rows, generate_rows(10_000));
        assert_eq!(rows[0].name, "document_00000.pdf");
        assert_eq!(rows[9_999].name, "document_09999.pdf");
        for row in &rows {
            assert!(!row.doc_type.is_empty());
            assert!(!row.folder.is_empty());
            // YYYY-MM-DD
            assert_eq!(row.date.len(), 10, "bad date {}", row.date);
        }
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
