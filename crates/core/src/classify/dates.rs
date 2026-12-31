//! The dates printed in a document. The classify schema allows only these, so a model can
//! choose the wrong one but never miscopy one ("20 November" as "2 November").

use std::collections::BTreeSet;
use std::sync::LazyLock;

use chrono::{Datelike, NaiveDate};
use regex::Regex;

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

// Constant patterns, checked by the tests: `expect` cannot fail at run time.
/// "20 November 2025", "20th Nov, 25", "20 NOV/NOV 25" (passports print the month twice).
static DAY_MONTH_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\b(\d{1,2})(?:st|nd|rd|th)?[ ./-]*(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*(?: ?/ ?[a-z]+)?[ .,/-]*(\d{4}|\d{2})\b",
    )
    .expect("a constant pattern")
});
/// "November 20, 2025".
static MONTH_DAY_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\b(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]* (\d{1,2})(?:st|nd|rd|th)?,? (\d{4})\b",
    )
    .expect("a constant pattern")
});
/// "20/11/2025", "20.11.25": day first, as in the UK.
static NUMBERS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(\d{1,2})[./ -](\d{1,2})[./ -](\d{4}|\d{2})\b").expect("a constant pattern")
});
static ISO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(\d{4})-(\d{2})-(\d{2})\b").expect("a constant pattern"));
/// A line whose letters are all spaced out: "1 4 / 1 1 / 2 0 2 6".
static SPACED_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\S(?: \S){3}").expect("a constant pattern"));

/// Every date in `text`, oldest first, each once. A P60 prints only the end of its tax year,
/// so each 5 April also gives the 6 April it started on.
pub fn dates_in(text: &str) -> Vec<NaiveDate> {
    let lines: Vec<String> = text.to_lowercase().lines().map(unspaced).collect();
    // One space between words, also across lines: "5 October" can end one line and "2026"
    // start the next.
    let lines = lines.join(" ");
    let text = lines.split_whitespace().collect::<Vec<_>>().join(" ");

    let mut dates = BTreeSet::new();
    for found in DAY_MONTH_YEAR.captures_iter(&text) {
        dates.extend(date(&found[3], month(&found[2]), &found[1]));
    }
    for found in MONTH_DAY_YEAR.captures_iter(&text) {
        dates.extend(date(&found[3], month(&found[1]), &found[2]));
    }
    for found in NUMBERS.captures_iter(&text) {
        dates.extend(date(&found[3], found[2].parse().ok(), &found[1]));
    }
    for found in ISO.captures_iter(&text) {
        dates.extend(date(&found[1], found[2].parse().ok(), &found[3]));
    }
    let tax_year_starts: Vec<NaiveDate> = dates
        .iter()
        .filter(|end| (end.month(), end.day()) == (4, 5))
        .filter_map(|end| NaiveDate::from_ymd_opt(end.year() - 1, 4, 6))
        .collect();
    dates.extend(tax_year_starts);
    dates.into_iter().collect()
}

fn unspaced(line: &str) -> String {
    let line = line.trim();
    if !SPACED_LINE.is_match(line) {
        return line.to_string();
    }
    // Two or more spaces are the real gaps between words.
    line.split("  ")
        .map(|word| word.replace(' ', ""))
        .collect::<Vec<_>>()
        .join(" ")
}

fn month(name: &str) -> Option<u32> {
    let at = MONTHS.iter().position(|month| *month == name)?;
    u32::try_from(at + 1).ok()
}

fn date(year: &str, month: Option<u32>, day: &str) -> Option<NaiveDate> {
    let year: i32 = year.parse().ok()?;
    let year = if year < 100 { 2000 + year } else { year };
    NaiveDate::from_ymd_opt(year, month?, day.parse().ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<String> {
        dates_in(text).iter().map(NaiveDate::to_string).collect()
    }

    #[test]
    fn dates_are_found_however_they_are_printed() {
        for text in [
            "Signed on 20 November 2025 by the landlord",
            "20th Nov, 2025",
            "20 NOV/NOV 25",
            "November 20, 2025",
            "20/11/2025 18:42",
            "20.11.25",
            "2025-11-20",
            "2 0 / 1 1 / 2 0 2 5   1 8 : 4 2",
            "20  November\t2025",
            "It was generated on 20 November\n2025.",
        ] {
            assert_eq!(found(text), ["2025-11-20"], "{text}");
        }
    }

    #[test]
    fn a_tax_year_end_also_gives_its_start() {
        assert_eq!(
            found("Tax year to 5 April 2026"),
            ["2025-04-06", "2026-04-05"]
        );
    }

    #[test]
    fn numbers_that_are_no_date_are_left_out() {
        assert!(found("QQ 98 76 54 C, 07700 900000, 32 January 2025, £1,350.00").is_empty());
    }
}
