//! Deterministic rule checks on a single document (spec §5, §7.5).
//!
//! These are the checks the model can never override. Every function takes the
//! `as_of` date as an argument: rule code never reads the clock, so a check gives
//! the same answer today, in CI and in an eval run months later.
//!
//! Reasons are shown on the Plan card and stay on this machine. They may hold
//! document dates, so traces and telemetry may carry only the rule and its outcome,
//! never the reason (spec §11). Reasons also never include the name on a document
//! or in the owner profile.

pub mod set;

use chrono::NaiveDate;

use crate::packs::Rule;
use crate::types::DocumentFields;

/// Who the pack is for: the name set in Settings (or `--owner` on the CLI) plus any
/// other spellings the person uses, e.g. a maiden name or a short first name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerProfile {
    pub name: String,
    pub aliases: Vec<String>,
}

/// The three possible answers of a rule check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Fail,
    /// The document lacks the data the rule needs (e.g. no expiry date was found).
    /// Kept apart from `Fail` so the UI can ask the user instead of rejecting the file.
    Unknown,
}

impl Outcome {
    /// The name shown to the model and stored with a saved plan.
    pub fn name(self) -> &'static str {
        match self {
            Outcome::Pass => "pass",
            Outcome::Fail => "fail",
            Outcome::Unknown => "unknown",
        }
    }

    /// Reads a stored name back; `None` for a name this version does not know.
    pub fn parse(name: &str) -> Option<Outcome> {
        match name {
            "pass" => Some(Outcome::Pass),
            "fail" => Some(Outcome::Fail),
            "unknown" => Some(Outcome::Unknown),
            _ => None,
        }
    }
}

/// What a result is about: a pack rule, or one of the checks the engine adds on its
/// own for every requirement. Those extra checks are not written in a pack's `rules:`
/// list, so they live here instead of in the YAML vocabulary (`packs::Rule`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// A rule named in the pack.
    Rule(Rule),
    /// The requirement's `count: N` field: at least N distinct files.
    Count(u32),
    /// The same file (same BLAKE3 hash) is not offered twice.
    NoDuplicateFiles,
    /// The candidate's type is one of the requirement's `doc_types`.
    DocType,
}

impl Check {
    /// The check's name without its value: a pack rule's YAML name, or `count`,
    /// `no_duplicate_files`, `doc_type`.
    pub fn name(self) -> &'static str {
        match self {
            Check::Rule(rule) => rule.name(),
            Check::Count(_) => "count",
            Check::NoDuplicateFiles => "no_duplicate_files",
            Check::DocType => "doc_type",
        }
    }
}

/// The result of one check, with a reason a person can read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleResult {
    pub check: Check,
    pub outcome: Outcome,
    pub reason: String,
}

/// Checks one rule against one document.
///
/// Returns `None` for rules that only make sense across several documents
/// (`most_recent`, `latest_tax_year`, `consecutive_months`, `covers_last_months`);
/// those are checked over the whole set by `set::check_requirement`.
pub fn check_single(
    rule: Rule,
    doc: &DocumentFields,
    as_of: NaiveDate,
    owner: &OwnerProfile,
) -> Option<RuleResult> {
    // No `_ =>` arm on purpose: a rule added to the vocabulary later must be
    // placed here by hand, so it can never be skipped by accident.
    match rule {
        Rule::NotExpired => Some(not_expired(doc, as_of)),
        Rule::MaxAgeDays(days) => Some(max_age_days(doc, as_of, days)),
        Rule::NameMatchesOwner => Some(name_matches_owner(doc, owner)),
        Rule::MostRecent
        | Rule::LatestTaxYear
        | Rule::ConsecutiveMonths
        | Rule::CoversLastMonths(_) => None,
    }
}

/// `not_expired`: the expiry date must be strictly after `as_of` (spec §5), so a
/// document that expires on the as-of date itself fails.
pub fn not_expired(doc: &DocumentFields, as_of: NaiveDate) -> RuleResult {
    let (outcome, reason) = match doc.expiry_date {
        None => (Outcome::Unknown, "no expiry date found".to_string()),
        Some(expiry) if expiry > as_of => (
            Outcome::Pass,
            format!("expires {expiry}, after the as-of date {as_of}"),
        ),
        Some(expiry) if expiry == as_of => {
            (Outcome::Fail, format!("expires on the as-of date {as_of}"))
        }
        Some(expiry) => (
            Outcome::Fail,
            format!("expired {expiry}, before the as-of date {as_of}"),
        ),
    };
    RuleResult {
        check: Check::Rule(Rule::NotExpired),
        outcome,
        reason,
    }
}

/// `max_age_days(n)`: issued at most `max_days` days before `as_of`.
/// Exactly `max_days` old passes. An issue date after `as_of` fails: a document
/// cannot be issued in the future, so the date was misread or `as_of` is wrong.
pub fn max_age_days(doc: &DocumentFields, as_of: NaiveDate, max_days: u32) -> RuleResult {
    let check = Check::Rule(Rule::MaxAgeDays(max_days));
    let Some(issued) = doc.issue_date else {
        return RuleResult {
            check,
            outcome: Outcome::Unknown,
            reason: "no issue date found".to_string(),
        };
    };

    let age = (as_of - issued).num_days();
    let (outcome, reason) = if age < 0 {
        (
            Outcome::Fail,
            format!("issued {issued}, after the as-of date {as_of}"),
        )
    } else if age <= i64::from(max_days) {
        (
            Outcome::Pass,
            format!("issued {issued}, {age} days before {as_of} (limit {max_days})"),
        )
    } else {
        (
            Outcome::Fail,
            format!("issued {issued}, {age} days before {as_of} (limit {max_days})"),
        )
    };
    RuleResult {
        check,
        outcome,
        reason,
    }
}

/// `name_matches_owner`: the name on the document matches the owner's name or one
/// of the aliases.
///
/// Both sides are reduced to a sorted list of lowercase words without accents, so
/// "EXAMPLE, Álex" matches "Alex Example". Word order is ignored because passports
/// and bank letters often put the surname first. Every word must match: a middle
/// name the profile does not list is a mismatch, and the user adds it as an alias.
pub fn name_matches_owner(doc: &DocumentFields, owner: &OwnerProfile) -> RuleResult {
    let check = Check::Rule(Rule::NameMatchesOwner);
    let result = |outcome, reason: &str| RuleResult {
        check,
        outcome,
        reason: reason.to_string(),
    };

    let doc_words = match doc.person_name.as_deref().map(name_words) {
        Some(words) if !words.is_empty() => words,
        _ => return result(Outcome::Unknown, "no person name found on document"),
    };

    let owner_names: Vec<Vec<String>> = std::iter::once(&owner.name)
        .chain(owner.aliases.iter())
        .map(|n| name_words(n))
        .filter(|words| !words.is_empty())
        .collect();
    if owner_names.is_empty() {
        return result(Outcome::Unknown, "owner profile has no name set");
    }

    if owner_names.contains(&doc_words) {
        result(Outcome::Pass, "name on document matches owner profile")
    } else {
        result(
            Outcome::Fail,
            "name on document does not match owner profile or aliases",
        )
    }
}

/// Splits a name into comparable words: lowercase, accents removed, punctuation
/// (commas, dots, hyphens, apostrophes) treated as a break, then sorted.
fn name_words(name: &str) -> Vec<String> {
    let mut plain = String::new();
    for c in name.to_lowercase().chars() {
        if is_combining_mark(c) {
            // A separate accent (e.g. "n" followed by U+0303 tilde) belongs to the
            // letter before it, so drop it rather than break the word in two.
            // Lowercasing "İ" also produces one: "i" plus U+0307 dot above.
            continue;
        }
        if c.is_alphanumeric() {
            plain.push_str(&fold_accent(c));
        } else {
            plain.push(' ');
        }
    }
    let mut words: Vec<String> = plain.split_whitespace().map(str::to_string).collect();
    words.sort();
    words
}

/// True for the Unicode "combining diacritical marks" block, U+0300 to U+036F:
/// accents stored as their own character after the letter they sit on.
fn is_combining_mark(c: char) -> bool {
    ('\u{0300}'..='\u{036F}').contains(&c)
}

/// Maps an accented lowercase Latin letter to its plain form, e.g. `é` -> `e`.
///
/// A hand-written table instead of a Unicode crate: it covers the letters UK
/// documents realistically carry, has no dependency, and stays easy to read.
/// Letters not listed are kept as they are.
fn fold_accent(c: char) -> String {
    let plain = match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => "a",
        'æ' => "ae",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'ď' | 'đ' | 'ð' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'ĥ' | 'ħ' => "h",
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => "i",
        'ĵ' => "j",
        'ķ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => "l",
        'ñ' | 'ń' | 'ņ' | 'ň' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => "o",
        'œ' => "oe",
        'ŕ' | 'ŗ' | 'ř' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => "s",
        'ß' => "ss",
        'ţ' | 'ť' | 'ŧ' | 'ț' => "t",
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => "u",
        'ŵ' => "w",
        'ý' | 'ÿ' | 'ŷ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        'þ' => "th",
        _ => return c.to_string(),
    };
    plain.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::DocType;

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    /// A document with every optional field empty; tests fill in what they need.
    fn doc() -> DocumentFields {
        DocumentFields {
            doc_type: DocType::Passport,
            confidence: 0.9,
            person_name: None,
            issue_date: None,
            expiry_date: None,
            period_start: None,
            period_end: None,
            issuer: None,
            evidence: None,
        }
    }

    fn named(name: &str) -> DocumentFields {
        DocumentFields {
            person_name: Some(name.to_string()),
            ..doc()
        }
    }

    fn owner(name: &str, aliases: &[&str]) -> OwnerProfile {
        OwnerProfile {
            name: name.to_string(),
            aliases: aliases.iter().map(|a| a.to_string()).collect(),
        }
    }

    /// The fixed as-of date most tests check against.
    fn as_of() -> NaiveDate {
        date(2026, 3, 15)
    }

    // --- not_expired ---

    #[test]
    fn not_expired_passes_when_expiry_is_after_as_of() {
        let d = DocumentFields {
            expiry_date: Some(date(2026, 3, 16)),
            ..doc()
        };
        let r = not_expired(&d, as_of());
        assert_eq!(r.outcome, Outcome::Pass);
        assert_eq!(r.check, Check::Rule(Rule::NotExpired));
        assert!(r.reason.contains("2026-03-16"));
    }

    #[test]
    fn not_expired_fails_when_expiry_is_the_as_of_date() {
        // Spec §5: the expiry date must be *after* as_of.
        let d = DocumentFields {
            expiry_date: Some(as_of()),
            ..doc()
        };
        let r = not_expired(&d, as_of());
        assert_eq!(r.outcome, Outcome::Fail);
        assert!(r.reason.contains("on the as-of date"));
    }

    #[test]
    fn not_expired_fails_when_expiry_is_before_as_of() {
        let d = DocumentFields {
            expiry_date: Some(date(2025, 1, 1)),
            ..doc()
        };
        assert_eq!(not_expired(&d, as_of()).outcome, Outcome::Fail);
    }

    #[test]
    fn not_expired_is_unknown_without_expiry_date() {
        let r = not_expired(&doc(), as_of());
        assert_eq!(r.outcome, Outcome::Unknown);
        assert_eq!(r.reason, "no expiry date found");
    }

    // --- max_age_days ---

    fn issued(y: i32, m: u32, d: u32) -> DocumentFields {
        DocumentFields {
            issue_date: Some(date(y, m, d)),
            ..doc()
        }
    }

    #[test]
    fn max_age_days_passes_at_exactly_n_days() {
        // 2026-03-15 minus 90 days is 2025-12-15.
        let r = max_age_days(&issued(2025, 12, 15), as_of(), 90);
        assert_eq!(r.outcome, Outcome::Pass);
        assert_eq!(r.check, Check::Rule(Rule::MaxAgeDays(90)));
        assert!(r.reason.contains("90 days"));
    }

    #[test]
    fn max_age_days_fails_at_n_plus_one_days() {
        let r = max_age_days(&issued(2025, 12, 14), as_of(), 90);
        assert_eq!(r.outcome, Outcome::Fail);
        assert!(r.reason.contains("91 days"));
    }

    #[test]
    fn max_age_days_passes_when_issued_on_as_of() {
        assert_eq!(
            max_age_days(&issued(2026, 3, 15), as_of(), 90).outcome,
            Outcome::Pass
        );
    }

    #[test]
    fn max_age_days_with_zero_allows_only_the_as_of_date() {
        assert_eq!(
            max_age_days(&issued(2026, 3, 15), as_of(), 0).outcome,
            Outcome::Pass
        );
        assert_eq!(
            max_age_days(&issued(2026, 3, 14), as_of(), 0).outcome,
            Outcome::Fail
        );
    }

    #[test]
    fn max_age_days_fails_when_issued_after_as_of() {
        let r = max_age_days(&issued(2026, 3, 16), as_of(), 90);
        assert_eq!(r.outcome, Outcome::Fail);
        assert!(r.reason.contains("after the as-of date"));
    }

    #[test]
    fn max_age_days_counts_a_leap_day() {
        // 2024 is a leap year: 2024-02-01 to 2024-03-02 is 30 days, not 29.
        let as_of = date(2024, 3, 2);
        assert_eq!(
            max_age_days(&issued(2024, 2, 1), as_of, 30).outcome,
            Outcome::Pass
        );
        assert_eq!(
            max_age_days(&issued(2024, 2, 1), as_of, 29).outcome,
            Outcome::Fail
        );
    }

    #[test]
    fn max_age_days_is_unknown_without_issue_date() {
        // Even with a period end set, the rule reads the issue date only (spec §5).
        let d = DocumentFields {
            period_end: Some(date(2026, 3, 1)),
            ..doc()
        };
        let r = max_age_days(&d, as_of(), 90);
        assert_eq!(r.outcome, Outcome::Unknown);
        assert_eq!(r.reason, "no issue date found");
    }

    // --- name_matches_owner ---

    fn name_outcome(doc_name: &str, profile: &OwnerProfile) -> Outcome {
        name_matches_owner(&named(doc_name), profile).outcome
    }

    #[test]
    fn name_matches_exact_name() {
        let r = name_matches_owner(&named("Alex Example"), &owner("Alex Example", &[]));
        assert_eq!(r.outcome, Outcome::Pass);
        assert_eq!(r.check, Check::Rule(Rule::NameMatchesOwner));
    }

    #[test]
    fn name_match_ignores_case_and_extra_spaces() {
        let p = owner("Alex Example", &[]);
        assert_eq!(name_outcome("ALEX EXAMPLE", &p), Outcome::Pass);
        assert_eq!(name_outcome("  alex   example ", &p), Outcome::Pass);
    }

    #[test]
    fn name_match_ignores_word_order_and_commas() {
        let p = owner("Alex Example", &[]);
        assert_eq!(name_outcome("EXAMPLE, Alex", &p), Outcome::Pass);
        assert_eq!(name_outcome("Example Alex", &p), Outcome::Pass);
    }

    #[test]
    fn name_match_ignores_diacritics_on_either_side() {
        let p = owner("Zoe Muller", &[]);
        assert_eq!(name_outcome("Zoë Müller", &p), Outcome::Pass);
        assert_eq!(name_outcome("ZOË MÜLLER", &p), Outcome::Pass);
        let p = owner("José Núñez", &[]);
        assert_eq!(name_outcome("JOSE NUNEZ", &p), Outcome::Pass);
    }

    #[test]
    fn name_match_drops_separate_combining_marks() {
        // "ñ" written as "n" + U+0303 combining tilde (decomposed form).
        let p = owner("Nunez", &[]);
        assert_eq!(name_outcome("Nu\u{0303}n\u{0303}ez", &p), Outcome::Pass);
        // Turkish dotted capital I lowercases to "i" + U+0307 combining dot.
        let p = owner("Ismail", &[]);
        assert_eq!(name_outcome("İSMAİL", &p), Outcome::Pass);
    }

    #[test]
    fn fold_accent_covers_common_letters() {
        assert_eq!(name_words("é ü ñ ø ł ß"), ["e", "l", "n", "o", "ss", "u"]);
        // Uppercase letters are lowered first, so they fold too.
        assert_eq!(
            name_words("ÉMILE ØSTERGÅRD ŁUKASZ"),
            ["emile", "lukasz", "ostergard"]
        );
    }

    #[test]
    fn name_match_treats_hyphen_and_apostrophe_as_breaks() {
        let p = owner("Sam Smith-Jones", &[]);
        assert_eq!(name_outcome("SAM SMITH JONES", &p), Outcome::Pass);
        assert_eq!(name_outcome("Sam Smith-Jones", &p), Outcome::Pass);
        let p = owner("Pat O'Brien", &[]);
        assert_eq!(name_outcome("PAT O BRIEN", &p), Outcome::Pass);
    }

    #[test]
    fn name_matches_through_an_alias() {
        let p = owner("Alexandra Example", &["Alex Example", "Alexandra Sample"]);
        assert_eq!(name_outcome("Alex Example", &p), Outcome::Pass);
        assert_eq!(name_outcome("ALEXANDRA SAMPLE", &p), Outcome::Pass);
    }

    #[test]
    fn name_with_unlisted_middle_name_fails() {
        let p = owner("Alex Example", &[]);
        assert_eq!(name_outcome("Alex Jordan Example", &p), Outcome::Fail);
        // Listing the full name as an alias fixes it.
        let p = owner("Alex Example", &["Alex Jordan Example"]);
        assert_eq!(name_outcome("Alex Jordan Example", &p), Outcome::Pass);
    }

    #[test]
    fn different_name_fails_and_reason_has_no_names() {
        let r = name_matches_owner(&named("Sam Sample"), &owner("Alex Example", &["Al Ex"]));
        assert_eq!(r.outcome, Outcome::Fail);
        // Reasons may reach traces: they must never carry a person's name.
        for word in ["Sam", "Sample", "Alex", "Example", "Al Ex"] {
            assert!(!r.reason.contains(word), "reason leaks `{word}`");
        }
    }

    #[test]
    fn name_match_is_unknown_without_person_name() {
        let p = owner("Alex Example", &[]);
        let r = name_matches_owner(&doc(), &p);
        assert_eq!(r.outcome, Outcome::Unknown);
        // A name made only of punctuation counts as missing too.
        assert_eq!(name_outcome(" - , ", &p), Outcome::Unknown);
    }

    #[test]
    fn name_match_is_unknown_when_owner_profile_is_empty() {
        let r = name_matches_owner(&named("Alex Example"), &owner("  ", &[""]));
        assert_eq!(r.outcome, Outcome::Unknown);
        assert_eq!(r.reason, "owner profile has no name set");
    }

    #[test]
    fn empty_owner_name_still_uses_aliases() {
        let p = owner("", &["Alex Example"]);
        assert_eq!(name_outcome("Alex Example", &p), Outcome::Pass);
    }

    // --- check_single ---

    #[test]
    fn check_single_runs_the_single_document_rules() {
        let d = DocumentFields {
            person_name: Some("Alex Example".to_string()),
            issue_date: Some(date(2026, 1, 1)),
            expiry_date: Some(date(2030, 1, 1)),
            ..doc()
        };
        let p = owner("Alex Example", &[]);
        for rule in [
            Rule::NotExpired,
            Rule::MaxAgeDays(90),
            Rule::NameMatchesOwner,
        ] {
            let r = check_single(rule, &d, as_of(), &p).expect("single-document rule");
            assert_eq!(r.check, Check::Rule(rule));
            assert_eq!(r.outcome, Outcome::Pass, "{rule:?}: {}", r.reason);
        }
    }

    #[test]
    fn check_single_skips_multi_document_rules() {
        let p = owner("Alex Example", &[]);
        for rule in [
            Rule::MostRecent,
            Rule::LatestTaxYear,
            Rule::ConsecutiveMonths,
            Rule::CoversLastMonths(3),
        ] {
            assert_eq!(check_single(rule, &doc(), as_of(), &p), None, "{rule:?}");
        }
    }
}
