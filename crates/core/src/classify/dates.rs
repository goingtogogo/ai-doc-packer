//! The dates printed in a document. The classify schema allows only these, so a model can
//! choose the wrong one but never miscopy one ("20 November" as "2 November").

use std::collections::BTreeSet;
use std::sync::LazyLock;

use chrono::{Datelike, NaiveDate};
use regex::{Captures, Regex};

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const DAY: &str = r"\b(\d{1,2})(?:st|nd|rd|th)?";
const MONTH: &str = "(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*";
const YEAR: &str = r"(\d{4}|\d{2})\b";
const TO: &str = " ?(?:to|until|[-–—]) ?";

// Every pattern is constant and checked by the tests: `expect` cannot fail at run time.
/// "1 March to 31 March 2026": only the end has a year.
static RANGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!("{DAY} ?{MONTH}{TO}{DAY} ?{MONTH},? {YEAR}")).expect("a constant pattern")
});
/// "1 to 31 March 2026".
static DAY_RANGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!("{DAY}{TO}{DAY} ?{MONTH},? {YEAR}")).expect("a constant pattern")
});
/// "20 November 2025", "20th Nov, 25", "20 NOV/NOV 25" (passports print the month twice).
static DAY_MONTH_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        "{DAY}[ ./-]*{MONTH}(?: ?/ ?[a-z]+)?[ .,/-]*{YEAR}"
    ))
    .expect("a constant pattern")
});
/// "November 20, 2025".
static MONTH_DAY_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\b{MONTH} (\d{{1,2}})(?:st|nd|rd|th)?,? (\d{{4}})\b"
    ))
    .expect("a constant pattern")
});
/// "20/11/2025", "20.11.25", "20 11 2025": day first, as in the UK. The same separator twice,
/// so "£10.50 01/03/2026" is not read as "50 01/03".
static NUMBERS: LazyLock<[Regex; 4]> = LazyLock::new(|| {
    [
        r"\b(\d{1,2})/(\d{1,2})/(\d{4}|\d{2})\b",
        r"\b(\d{1,2})\.(\d{1,2})\.(\d{4}|\d{2})\b",
        r"\b(\d{1,2})-(\d{1,2})-(\d{4}|\d{2})\b",
        r"\b(\d{1,2}) (\d{1,2}) (\d{4})\b",
    ]
    .map(|pattern| Regex::new(pattern).expect("a constant pattern"))
});
static ISO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(\d{4})-(\d{2})-(\d{2})\b").expect("a constant pattern"));
/// What follows a number that is no year: the pence of "1 Mar 45.00", or the month of
/// "1 Mar 31 Mar 2026".
static NOT_A_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"^(?:[.,]\d|(?:st|nd|rd|th)?[ ./-]*{MONTH})")).expect("a constant pattern")
});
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
    add_dates(&RANGE, &text, &mut dates, |found| {
        range(&found[1], &found[2], &found[3], &found[4], &found[5])
    });
    add_dates(&DAY_RANGE, &text, &mut dates, |found| {
        range(&found[1], &found[3], &found[2], &found[3], &found[4])
    });
    add_dates(&DAY_MONTH_YEAR, &text, &mut dates, |found| {
        let after = &text[found.get(0)?.end()..];
        if NOT_A_YEAR.is_match(after) {
            return None;
        }
        Some(vec![date(&found[3], month(&found[2]), &found[1])?])
    });
    add_dates(&MONTH_DAY_YEAR, &text, &mut dates, |found| {
        Some(vec![date(&found[3], month(&found[1]), &found[2])?])
    });
    for pattern in NUMBERS.iter() {
        add_dates(pattern, &text, &mut dates, |found| {
            Some(vec![date(&found[3], found[2].parse().ok(), &found[1])?])
        });
    }
    add_dates(&ISO, &text, &mut dates, |found| {
        Some(vec![date(&found[1], found[2].parse().ok(), &found[3])?])
    });
    let tax_year_starts: Vec<NaiveDate> = dates
        .iter()
        .filter(|end| (end.month(), end.day()) == (4, 5))
        .filter_map(|end| NaiveDate::from_ymd_opt(end.year() - 1, 4, 6))
        .collect();
    dates.extend(tax_year_starts);
    dates.into_iter().collect()
}

/// Adds what `read` makes of each match. A match that is no date is tried again from its
/// second word: it may have started one number too early.
fn add_dates(
    pattern: &Regex,
    text: &str,
    dates: &mut BTreeSet<NaiveDate>,
    read: impl Fn(&Captures) -> Option<Vec<NaiveDate>>,
) {
    let mut from = 0;
    while let Some(found) = pattern.captures_at(text, from)
        && let (Some(all), Some(first)) = (found.get(0), found.get(1))
    {
        from = match read(&found) {
            Some(read) => {
                dates.extend(read);
                all.end()
            }
            None => first.end(),
        };
    }
}

/// Both ends of a period with one year: "6 December to 5 January 2026" started in 2025.
fn range(
    first_day: &str,
    first_month: &str,
    last_day: &str,
    last_month: &str,
    year: &str,
) -> Option<Vec<NaiveDate>> {
    let end = date(year, month(last_month), last_day)?;
    let start = date(year, month(first_month), first_day)?;
    if start < end {
        return Some(vec![start, end]);
    }
    // "30 - 20 November 2025" is the end of a time, not a period.
    if first_month == last_month {
        return None;
    }
    Some(vec![start.with_year(start.year() - 1)?, end])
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
    // Two digits: "98" is 1998, not a date far in the future.
    let year = match year {
        0..70 => 2000 + year,
        70..100 => 1900 + year,
        _ => year,
    };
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
    fn a_number_before_a_date_does_not_hide_it() {
        for text in [
            "£1,350.00 01/03/2026",
            "10.50 01/03/2026",
            "page 1 01/03/2026",
            "1,350.00 01 03 2026",
            "balance 12 1 March 2026",
        ] {
            assert_eq!(found(text), ["2026-03-01"], "{text}");
        }
    }

    #[test]
    fn a_period_with_one_year_gives_both_its_dates() {
        for text in [
            "1 March to 31 March 2026",
            "1 Mar - 31 Mar 2026",
            "1st March – 31st March, 2026",
            "1 to 31 March 2026",
            "1 March 31 March 2026 1 to 31 March 2026",
        ] {
            assert_eq!(found(text), ["2026-03-01", "2026-03-31"], "{text}");
        }
        assert_eq!(
            found("6 December to 5 January 2026"),
            ["2025-12-06", "2026-01-05"]
        );
        // A time, not the first day of a period.
        assert_eq!(found("10:30 - 20 November 2025"), ["2025-11-20"]);
    }

    #[test]
    fn an_amount_or_the_next_date_is_not_a_year() {
        assert!(found("1 Mar 45.00 card payment").is_empty());
        assert_eq!(found("1 Mar 31 Mar 2026"), ["2026-03-31"]);
    }

    #[test]
    fn two_digits_can_be_a_year_of_the_last_century() {
        assert_eq!(found("19-01-98"), ["1998-01-19"]);
        assert_eq!(found("19 Jan 25"), ["2025-01-19"]);
    }

    #[test]
    fn numbers_that_are_no_date_are_left_out() {
        assert!(found("QQ 98 76 54 C, 07700 900000, 32 January 2025, £1,350.00").is_empty());
    }
}
