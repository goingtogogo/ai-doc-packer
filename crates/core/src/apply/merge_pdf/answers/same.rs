//! Whether two texts are the same answer to a person. Forms often store "1234.5" and show
//! "GBP 1,234.50", or store "2026-12-26" and show "26 Dec 2026".

use std::sync::LazyLock;

use regex::Regex;

pub(super) fn is_same_answer(value: &str, look: &str) -> bool {
    letters_and_digits(value) == letters_and_digits(look)
        || is_same_number(value, look)
        || is_same_date(value, look)
}

fn letters_and_digits(text: &str) -> String {
    let kept = text.chars().filter(|char| char.is_alphanumeric());
    kept.flat_map(char::to_lowercase).collect()
}

/// The one number in a text, and the words around it.
struct Amount {
    /// The number, and how many digits it has after the point. "1,234" is 1234 in some countries
    /// and 1.234 in others, so both are kept.
    readings: Vec<(f64, usize)>,
    may_be_thousands: bool,
    words: String,
    is_percent: bool,
}

fn is_same_number(value: &str, look: &str) -> bool {
    let (Some(value), Some(look)) = (amount(value), amount(look)) else {
        return false;
    };
    let has_other_words =
        !value.words.is_empty() && !look.words.is_empty() && value.words != look.words;
    // 0.2 is shown as 20%.
    let factor = if look.is_percent && !value.is_percent {
        100.0
    } else {
        1.0
    };
    let value_may_be_thousands = value.may_be_thousands;
    let is_near = |value: f64, (look, decimals): (f64, usize)| {
        // The look may be rounded. But "1,500" is not "2".
        let is_exact = value_may_be_thousands && decimals == 0;
        let rounding = if is_exact {
            0.0
        } else {
            0.5 * 0.1_f64.powi(decimals as i32)
        } + 1e-9;
        (value - look).abs() <= rounding || (value * factor - look).abs() <= rounding
    };
    let mut readings = value.readings.iter();
    !has_other_words && readings.any(|(a, _)| look.readings.iter().any(|b| is_near(*a, *b)))
}

fn amount(text: &str) -> Option<Amount> {
    static NUMBER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[.,]?\d(?:[\d.,'’\s]*\d)?").expect("a valid pattern"));
    let mut found = NUMBER.find_iter(text);
    let number = found.next()?;
    let digits = number.as_str().chars().filter(char::is_ascii_digit).count();
    // More than 15 digits don't fit into a number here, and are no amount.
    if found.next().is_some() || digits > 15 {
        return None;
    }
    let marks = |char: char| char == '.' || char == ',';
    let kept: String = number
        .as_str()
        .chars()
        .filter(|char| char.is_ascii_digit() || marks(*char))
        .collect();
    let whole = |text: &str| text.replace(marks, "");
    let (before, after) = kept.rsplit_once(marks).unwrap_or((&kept, ""));
    let last_mark = &kept[before.len()..kept.len() - after.len()];
    let is_repeated = before.contains(last_mark) && !last_mark.is_empty();
    let has_other_mark = before.contains(marks) && !is_repeated;
    let with_point = format!("{}.{after}", whole(before));
    let mut readings = Vec::new();
    if !is_repeated {
        readings.push((format!("0{with_point}").parse().ok()?, after.len()));
    }
    let may_be_thousands = after.len() == 3
        && !has_other_mark
        && (1..=3).contains(&before.len())
        && !before.starts_with('0');
    if is_repeated || may_be_thousands {
        readings.push((whole(&kept).parse().ok()?, 0));
    }
    let words = [&text[..number.start()], &text[number.end()..]].concat();
    Some(Amount {
        readings,
        may_be_thousands,
        words: letters_and_digits(&words),
        is_percent: words.contains('%'),
    })
}

/// Day, month and year in any order, as the two may be written in different ways.
fn is_same_date(value: &str, look: &str) -> bool {
    let (Some(mut left), Some(look)) = (date_parts(value), date_parts(look)) else {
        return false;
    };
    let is_date = left.len() == 3
        && left.iter().any(|part| (1..=12).contains(part))
        && left.iter().filter(|part| (1..=31).contains(*part)).count() > 1;
    // A look may show the month and year only.
    is_date
        && look.len() > 1
        && look.iter().all(|part| {
            let place = left.iter().position(|left| left == part);
            place.map(|place| left.remove(place)).is_some()
        })
}

/// `None` if there is anything else in the text. Of a year only the last two digits count.
fn date_parts(text: &str) -> Option<Vec<u32>> {
    static PARTS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\d+|\p{L}+").expect("a valid pattern"));
    let mut parts = Vec::new();
    for part in PARTS.find_iter(text) {
        let part = part.as_str().to_lowercase();
        // 20261226
        if part.len() == 8 && part.bytes().all(|byte| byte.is_ascii_digit()) {
            for place in [2..4, 4..6, 6..8] {
                parts.push(part[place].parse().ok()?);
            }
            continue;
        }
        if let Ok(number) = part.parse::<u32>() {
            parts.push(if part.len() == 4 {
                number % 100
            } else {
                number
            });
        } else if let Some(month) = month(&part) {
            parts.push(month);
        } else if !is_day_word(&part) {
            return None;
        }
    }
    Some(parts)
}

fn month(word: &str) -> Option<u32> {
    let months = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    let is_it = |month: &&str| word.len() >= 3 && month.starts_with(word);
    Some(months.iter().position(is_it)? as u32 + 1)
}

/// "Saturday, 26th of December"
fn is_day_word(word: &str) -> bool {
    let days = [
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
        "sunday",
    ];
    ["st", "nd", "rd", "th", "of", "the"].contains(&word)
        || word.len() >= 3 && days.iter().any(|day| day.starts_with(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatted_amounts_and_dates_are_the_same_answer() {
        for (value, look) in [
            ("1234.5", "GBP 1,234.50"),
            ("1234.5", "£1,234.50"),
            ("1234.5", "1.234,50 €"),
            ("1234.5", "1 234,50 EUR"),
            ("1234.5", "1\u{a0}234,50"),
            ("1234.5", "CHF 1’234.50"),
            ("1234567", "1,234,567.00"),
            ("1234567", "1.234.567"),
            ("1234", "1,234"),
            ("1.234", "1,234"),
            ("1234.567", "1,234.57"),
            ("1234.5", "1,235"),
            ("1234.567", "1,235"),
            ("1.234", "1.23"),
            ("0.125", "0.13"),
            ("1,500", "1500.00"),
            ("-1234.5", "(1,234.50)"),
            (".5", "0.50"),
            ("100", "100.00"),
            ("0.2", "20%"),
            ("20", "20 %"),
            ("2026-12-26", "26/12/2026"),
            ("20261226", "26/12/2026"),
            ("20261226", "26 December 2026"),
            ("2026-12-26", "12/26/26"),
            ("2026-12-26", "26 Dec 2026"),
            ("2026-12-26", "Saturday, 26th of December 2026"),
            ("26.12.2026", "December 26, 2026"),
            ("2026-09-05", "5 Sept 2026"),
            ("2026-12-26", "12/26"),
            ("Anna  Maria", "ANNA MARIA"),
            ("020 7946 0958", "(020) 7946-0958"),
            ("AB123456C", "AB 12 34 56 C"),
            ("one\ntwo", "one two"),
        ] {
            assert!(is_same_answer(value, look), "{value} and {look}");
        }
    }

    #[test]
    fn really_different_answers_are_noticed() {
        for (value, look) in [
            ("100", "900"),
            ("100", "Look says 900"),
            ("1,500", "2"),
            ("1,234", "1"),
            ("20261226", "27/12/2026"),
            ("1234.5", "1,234.60"),
            ("1234.5", "12,345.00"),
            ("100 GBP", "100 USD"),
            ("Anna", "Boris"),
            ("Anna", "Anna Maria"),
            ("2026-12-26", "27/12/2026"),
            ("2026-12-26", "26 Nov 2026"),
            ("2026-12-26", "26/12/2025"),
            ("12-34-56", "34-12-56"),
            ("1234567890123456789", "1234567890123456780"),
            ("Flat 3, 12 High Street", "Flat 3, 14 High Street"),
        ] {
            assert!(!is_same_answer(value, look), "{value} and {look}");
        }
    }
}
