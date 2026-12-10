//! Pack definitions: YAML files in `packs/` that say which documents a pack needs and
//! which rules each must pass (spec §5).
//!
//! Loading happens in two steps on purpose: serde reads the YAML into loose "raw"
//! structs (strings and plain YAML values), then `validate` turns them into the typed
//! `Pack`. Doing the checks by hand, not with serde attributes, lets every mistake in a
//! hand-written pack name the requirement it is in and say how to fix it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_yaml_ng::Value;

use crate::types::DocType;

/// A validated pack definition.
#[derive(Debug, Clone, PartialEq)]
pub struct Pack {
    pub id: String,
    pub name: String,
    pub requirements: Vec<Requirement>,
}

/// One slot in a pack, e.g. "Passport" or "Payslips, last 3 months".
#[derive(Debug, Clone, PartialEq)]
pub struct Requirement {
    pub id: String,
    pub label: String,
    /// Any of these types can fill the slot (e.g. utility bill or council tax bill).
    pub doc_types: Vec<DocType>,
    /// The least number of distinct documents the slot needs; more is fine.
    /// Always at least 1.
    pub count: u32,
    /// An optional slot may stay empty without making the pack incomplete.
    pub optional: bool,
    pub rules: Vec<Rule>,
}

/// The rule vocabulary (spec §5). The rule engine gives each one its meaning; this
/// module only checks that a pack names rules that exist, with the right value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// The document's expiry date is after the as-of date.
    NotExpired,
    /// Of several candidates, pick the newest one.
    MostRecent,
    /// Issued no more than this many days before the as-of date.
    MaxAgeDays(u32),
    /// The person name on the document matches the owner profile.
    NameMatchesOwner,
    /// Covers the latest complete UK tax year as of the as-of date.
    LatestTaxYear,
    /// The documents' periods follow each other month by month, with no gap.
    ConsecutiveMonths,
    /// Together the documents' periods cover this many months back from the newest
    /// period end, which must fall within 31 days before the as-of date.
    CoversLastMonths(u32),
}

impl Rule {
    /// The name the rule has in pack YAML, without its value.
    pub fn name(self) -> &'static str {
        match self {
            Rule::NotExpired => "not_expired",
            Rule::MostRecent => "most_recent",
            Rule::MaxAgeDays(_) => "max_age_days",
            Rule::NameMatchesOwner => "name_matches_owner",
            Rule::LatestTaxYear => "latest_tax_year",
            Rule::ConsecutiveMonths => "consecutive_months",
            Rule::CoversLastMonths(_) => "covers_last_months",
        }
    }
}

/// Rules written as a bare name: `not_expired`.
const BARE_RULES: [&str; 5] = [
    "not_expired",
    "most_recent",
    "name_matches_owner",
    "latest_tax_year",
    "consecutive_months",
];

/// Rules written as a one-key map with a whole number: `{ max_age_days: 90 }`.
const VALUE_RULES: [&str; 2] = ["max_age_days", "covers_last_months"];

/// Everything that can go wrong loading a pack. Each message names the requirement
/// at fault, because pack files are written by hand.
#[derive(Debug, thiserror::Error)]
pub enum PackError {
    #[error("cannot read pack file {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },

    #[error("pack YAML is not valid: {0}")]
    Yaml(#[from] serde_yaml_ng::Error),

    #[error("pack `{pack}` has no requirements")]
    NoRequirements { pack: String },

    #[error("requirement id `{requirement}` is used more than once")]
    DuplicateRequirement { requirement: String },

    #[error("requirement `{requirement}`: doc_types is empty")]
    NoDocTypes { requirement: String },

    #[error("requirement `{requirement}`: unknown doc type `{doc_type}` (valid: {valid})")]
    UnknownDocType {
        requirement: String,
        doc_type: String,
        valid: String,
    },

    #[error("requirement `{requirement}`: count must be at least 1, got {count}")]
    BadCount { requirement: String, count: i64 },

    #[error("requirement `{requirement}`: unknown rule `{rule}` (valid: {valid})")]
    UnknownRule {
        requirement: String,
        rule: String,
        valid: String,
    },

    #[error("requirement `{requirement}`: doc type `{doc_type}` is listed more than once")]
    DuplicateDocType {
        requirement: String,
        doc_type: String,
    },

    #[error("requirement `{requirement}`: rule `{rule}` is listed more than once")]
    DuplicateRule { requirement: String, rule: String },

    #[error("requirement `{requirement}`: {message}")]
    BadRule {
        requirement: String,
        message: String,
    },
}

// The raw shape of the YAML. `deny_unknown_fields` turns a typo like `doctypes:`
// into an error instead of a silently empty field.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPack {
    id: String,
    name: String,
    requirements: Vec<RawRequirement>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRequirement {
    id: String,
    label: String,
    doc_types: Vec<String>,
    // Signed, so `count: 0` and `count: -1` reach our clear error, not a serde one.
    count: i64,
    #[serde(default)]
    optional: bool,
    // Plain YAML values: a rule can be a string or a map, checked in `parse_rule`.
    #[serde(default)]
    rules: Vec<Value>,
}

/// Reads and validates one pack file.
pub fn load_pack(path: &Path) -> Result<Pack, PackError> {
    let text = std::fs::read_to_string(path).map_err(|source| PackError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    parse_pack(&text)
}

/// Parses and validates a pack from YAML text.
pub fn parse_pack(yaml: &str) -> Result<Pack, PackError> {
    let raw: RawPack = serde_yaml_ng::from_str(yaml)?;
    validate(raw)
}

fn validate(raw: RawPack) -> Result<Pack, PackError> {
    if raw.requirements.is_empty() {
        return Err(PackError::NoRequirements { pack: raw.id });
    }

    let mut seen_ids = HashSet::new();
    let mut requirements = Vec::new();
    for req in raw.requirements {
        if !seen_ids.insert(req.id.clone()) {
            return Err(PackError::DuplicateRequirement {
                requirement: req.id,
            });
        }
        requirements.push(validate_requirement(req)?);
    }

    Ok(Pack {
        id: raw.id,
        name: raw.name,
        requirements,
    })
}

fn validate_requirement(raw: RawRequirement) -> Result<Requirement, PackError> {
    if raw.doc_types.is_empty() {
        return Err(PackError::NoDocTypes {
            requirement: raw.id,
        });
    }
    let mut doc_types = Vec::new();
    for name in &raw.doc_types {
        match DocType::from_name(name) {
            // A repeat is almost always a copy-paste slip, so say so instead of ignoring it.
            Some(t) if doc_types.contains(&t) => {
                return Err(PackError::DuplicateDocType {
                    requirement: raw.id.clone(),
                    doc_type: name.clone(),
                });
            }
            Some(t) => doc_types.push(t),
            None => {
                return Err(PackError::UnknownDocType {
                    requirement: raw.id.clone(),
                    doc_type: name.clone(),
                    valid: valid_doc_types(),
                });
            }
        }
    }

    // `u32::try_from` also rejects absurdly large counts that would not fit.
    let count = match u32::try_from(raw.count) {
        Ok(n) if n >= 1 => n,
        _ => {
            return Err(PackError::BadCount {
                requirement: raw.id,
                count: raw.count,
            });
        }
    };

    let mut rules = Vec::new();
    for value in &raw.rules {
        let rule = parse_rule(&raw.id, value)?;
        // Compare by name, so `{ max_age_days: 30 }` and `{ max_age_days: 90 }` in one
        // requirement also count as a repeat: the pack would contradict itself.
        if rules.iter().any(|r: &Rule| r.name() == rule.name()) {
            return Err(PackError::DuplicateRule {
                requirement: raw.id,
                rule: rule.name().to_string(),
            });
        }
        rules.push(rule);
    }

    Ok(Requirement {
        id: raw.id,
        label: raw.label,
        doc_types,
        count,
        optional: raw.optional,
        rules,
    })
}

/// Turns one entry of a `rules:` list into a `Rule`.
fn parse_rule(requirement: &str, value: &Value) -> Result<Rule, PackError> {
    let bad = |message: String| PackError::BadRule {
        requirement: requirement.to_string(),
        message,
    };

    match value {
        // Bare form: `not_expired`.
        Value::String(name) => match name.as_str() {
            "not_expired" => Ok(Rule::NotExpired),
            "most_recent" => Ok(Rule::MostRecent),
            "name_matches_owner" => Ok(Rule::NameMatchesOwner),
            "latest_tax_year" => Ok(Rule::LatestTaxYear),
            "consecutive_months" => Ok(Rule::ConsecutiveMonths),
            other if VALUE_RULES.contains(&other) => Err(bad(format!(
                "rule `{other}` needs a number, e.g. `{{ {other}: 90 }}`"
            ))),
            other => Err(unknown_rule(requirement, other)),
        },

        // Map form: `{ max_age_days: 90 }`.
        Value::Mapping(map) => {
            if map.len() != 1 {
                return Err(bad(
                    "a rule map must have exactly one key, e.g. `{ max_age_days: 90 }`".into(),
                ));
            }
            // Safe: the map has exactly one entry (checked just above).
            let Some((key, arg)) = map.iter().next() else {
                return Err(bad("empty rule map".into()));
            };
            let Some(name) = key.as_str() else {
                return Err(bad("a rule name must be text".into()));
            };
            if BARE_RULES.contains(&name) {
                return Err(bad(format!(
                    "rule `{name}` takes no value; write it as `{name}`"
                )));
            }
            if !VALUE_RULES.contains(&name) {
                return Err(unknown_rule(requirement, name));
            }
            let number = arg
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n >= 1)
                .ok_or_else(|| bad(format!("rule `{name}` needs a whole number of 1 or more")))?;
            match name {
                "max_age_days" => Ok(Rule::MaxAgeDays(number)),
                _ => Ok(Rule::CoversLastMonths(number)),
            }
        }

        _ => Err(bad(
            "a rule must be a name like `not_expired` or a map like `{ max_age_days: 90 }`".into(),
        )),
    }
}

fn unknown_rule(requirement: &str, rule: &str) -> PackError {
    // `count` is in the vocabulary, but as a requirement field. Point there instead of
    // calling it unknown, because putting it in `rules:` is an easy mistake.
    if rule == "count" {
        return count_is_not_a_rule(requirement);
    }
    let mut valid: Vec<&str> = BARE_RULES.to_vec();
    valid.extend(VALUE_RULES);
    PackError::UnknownRule {
        requirement: requirement.to_string(),
        rule: rule.to_string(),
        valid: valid.join(", "),
    }
}

fn count_is_not_a_rule(requirement: &str) -> PackError {
    PackError::BadRule {
        requirement: requirement.to_string(),
        message: "`count` is a requirement field, not a rule; write `count: 3` next to `doc_types`"
            .into(),
    }
}

fn valid_doc_types() -> String {
    let names: Vec<&str> = DocType::ALL.iter().map(|t| t.as_str()).collect();
    names.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Path to a pack shipped in the repo's `packs/` folder.
    fn repo_pack(file: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packs")
            .join(file)
    }

    /// A one-requirement pack whose requirement body is `body` (YAML, indented 4).
    fn pack_with(body: &str) -> String {
        format!("id: t\nname: Test\nrequirements:\n  - id: r\n    label: R\n{body}")
    }

    fn err_text(yaml: &str) -> String {
        parse_pack(yaml).unwrap_err().to_string()
    }

    #[test]
    fn spec_example_parses() {
        // The pack shape from spec §5, verbatim.
        let yaml = "
id: uk-visa
name: UK visa application
requirements:
  - id: passport
    label: Passport
    doc_types: [passport]
    count: 1
    rules: [not_expired, most_recent]
  - id: proof_of_address
    label: Proof of address
    doc_types: [utility_bill, council_tax_bill]
    count: 1
    rules: [{ max_age_days: 90 }, name_matches_owner]
";
        let pack = parse_pack(yaml).unwrap();
        assert_eq!(pack.id, "uk-visa");
        assert_eq!(pack.requirements.len(), 2);
        let passport = &pack.requirements[0];
        assert_eq!(passport.doc_types, vec![DocType::Passport]);
        assert_eq!(passport.count, 1);
        assert!(!passport.optional);
        assert_eq!(passport.rules, vec![Rule::NotExpired, Rule::MostRecent]);
        let address = &pack.requirements[1];
        assert_eq!(
            address.doc_types,
            vec![DocType::UtilityBill, DocType::CouncilTaxBill]
        );
        assert_eq!(
            address.rules,
            vec![Rule::MaxAgeDays(90), Rule::NameMatchesOwner]
        );
    }

    #[test]
    fn every_rule_in_the_vocabulary_parses() {
        let yaml = pack_with(
            "    doc_types: [payslip]\n    count: 3\n    rules: [not_expired, most_recent, \
             { max_age_days: 30 }, name_matches_owner, latest_tax_year, consecutive_months, \
             { covers_last_months: 3 }]\n",
        );
        let pack = parse_pack(&yaml).unwrap();
        assert_eq!(
            pack.requirements[0].rules,
            vec![
                Rule::NotExpired,
                Rule::MostRecent,
                Rule::MaxAgeDays(30),
                Rule::NameMatchesOwner,
                Rule::LatestTaxYear,
                Rule::ConsecutiveMonths,
                Rule::CoversLastMonths(3),
            ]
        );
    }

    #[test]
    fn rules_and_optional_have_defaults() {
        let pack = parse_pack(&pack_with("    doc_types: [p60]\n    count: 1\n")).unwrap();
        assert!(pack.requirements[0].rules.is_empty());
        assert!(!pack.requirements[0].optional);
    }

    #[test]
    fn optional_flag_is_read() {
        let yaml =
            pack_with("    doc_types: [employment_letter]\n    count: 1\n    optional: true\n");
        assert!(parse_pack(&yaml).unwrap().requirements[0].optional);
    }

    #[test]
    fn unknown_rule_is_an_error() {
        let msg = err_text(&pack_with(
            "    doc_types: [passport]\n    count: 1\n    rules: [not_expird]\n",
        ));
        assert!(msg.contains("requirement `r`"), "{msg}");
        assert!(msg.contains("unknown rule `not_expird`"), "{msg}");
        assert!(msg.contains("not_expired"), "lists valid rules: {msg}");
    }

    #[test]
    fn unknown_rule_in_map_form_is_an_error() {
        let msg = err_text(&pack_with(
            "    doc_types: [passport]\n    count: 1\n    rules: [{ max_age: 90 }]\n",
        ));
        assert!(msg.contains("unknown rule `max_age`"), "{msg}");
    }

    #[test]
    fn value_rule_without_a_value_is_an_error() {
        let msg = err_text(&pack_with(
            "    doc_types: [utility_bill]\n    count: 1\n    rules: [max_age_days]\n",
        ));
        assert!(msg.contains("`max_age_days` needs a number"), "{msg}");
    }

    #[test]
    fn bare_rule_with_a_value_is_an_error() {
        let msg = err_text(&pack_with(
            "    doc_types: [passport]\n    count: 1\n    rules: [{ not_expired: 1 }]\n",
        ));
        assert!(msg.contains("`not_expired` takes no value"), "{msg}");
    }

    #[test]
    fn rule_value_must_be_a_positive_whole_number() {
        for bad in ["0", "-5", "1.5", "ninety", "99999999999"] {
            let msg = err_text(&pack_with(&format!(
                "    doc_types: [utility_bill]\n    count: 1\n    rules: [{{ max_age_days: {bad} }}]\n"
            )));
            assert!(msg.contains("whole number of 1 or more"), "{bad}: {msg}");
        }
    }

    #[test]
    fn rule_map_with_two_keys_is_an_error() {
        let msg = err_text(&pack_with(
            "    doc_types: [payslip]\n    count: 1\n    rules: [{ max_age_days: 9, covers_last_months: 3 }]\n",
        ));
        assert!(msg.contains("exactly one key"), "{msg}");
    }

    #[test]
    fn rule_of_another_yaml_shape_is_an_error() {
        let msg = err_text(&pack_with(
            "    doc_types: [payslip]\n    count: 1\n    rules: [[not_expired]]\n",
        ));
        assert!(msg.contains("a rule must be a name"), "{msg}");
    }

    #[test]
    fn count_inside_rules_points_to_the_field() {
        for rules in ["[count]", "[{ count: 3 }]"] {
            let msg = err_text(&pack_with(&format!(
                "    doc_types: [payslip]\n    count: 1\n    rules: {rules}\n"
            )));
            assert!(
                msg.contains("`count` is a requirement field"),
                "{rules}: {msg}"
            );
        }
    }

    #[test]
    fn unknown_doc_type_is_an_error() {
        let msg = err_text(&pack_with(
            "    doc_types: [passport, library_card]\n    count: 1\n",
        ));
        assert!(msg.contains("requirement `r`"), "{msg}");
        assert!(msg.contains("unknown doc type `library_card`"), "{msg}");
        assert!(msg.contains("driving_licence"), "lists valid types: {msg}");
    }

    #[test]
    fn empty_doc_types_is_an_error() {
        let msg = err_text(&pack_with("    doc_types: []\n    count: 1\n"));
        assert!(msg.contains("doc_types is empty"), "{msg}");
    }

    #[test]
    fn count_below_one_is_an_error() {
        for count in ["0", "-1"] {
            let msg = err_text(&pack_with(&format!(
                "    doc_types: [payslip]\n    count: {count}\n"
            )));
            assert!(
                msg.contains(&format!("count must be at least 1, got {count}")),
                "{msg}"
            );
        }
    }

    #[test]
    fn duplicate_requirement_id_is_an_error() {
        let yaml = "
id: t
name: Test
requirements:
  - { id: payslips, label: A, doc_types: [payslip], count: 1 }
  - { id: payslips, label: B, doc_types: [payslip], count: 1 }
";
        let msg = err_text(yaml);
        assert!(msg.contains("`payslips` is used more than once"), "{msg}");
    }

    #[test]
    fn pack_without_requirements_is_an_error() {
        let msg = err_text("id: t\nname: Test\nrequirements: []\n");
        assert!(msg.contains("has no requirements"), "{msg}");
    }

    #[test]
    fn misspelled_field_is_an_error() {
        // `doctypes` instead of `doc_types`: must fail, not load an empty slot.
        let msg = err_text(&pack_with("    doctypes: [payslip]\n    count: 1\n"));
        assert!(msg.contains("doctypes"), "{msg}");
    }

    #[test]
    fn missing_file_is_a_read_error() {
        let err = load_pack(Path::new("no/such/pack.yaml")).unwrap_err();
        assert!(matches!(err, PackError::Read { .. }), "{err}");
    }

    #[test]
    fn duplicate_doc_type_in_a_requirement_is_an_error() {
        let msg = err_text(&pack_with(
            "    doc_types: [utility_bill, council_tax_bill, utility_bill]\n    count: 1\n",
        ));
        assert!(msg.contains("requirement `r`"), "{msg}");
        assert!(
            msg.contains("doc type `utility_bill` is listed more than once"),
            "{msg}"
        );
    }

    #[test]
    fn duplicate_rule_in_a_requirement_is_an_error() {
        let msg = err_text(&pack_with(
            "    doc_types: [passport]\n    count: 1\n    rules: [not_expired, most_recent, not_expired]\n",
        ));
        assert!(msg.contains("requirement `r`"), "{msg}");
        assert!(
            msg.contains("rule `not_expired` is listed more than once"),
            "{msg}"
        );
    }

    #[test]
    fn same_value_rule_twice_is_an_error_even_with_different_values() {
        let msg = err_text(&pack_with(
            "    doc_types: [utility_bill]\n    count: 1\n    rules: [{ max_age_days: 30 }, { max_age_days: 90 }]\n",
        ));
        assert!(
            msg.contains("rule `max_age_days` is listed more than once"),
            "{msg}"
        );
    }

    #[test]
    fn same_rule_in_different_requirements_is_fine() {
        let yaml = "
id: t
name: Test
requirements:
  - { id: a, label: A, doc_types: [passport], count: 1, rules: [not_expired] }
  - { id: b, label: B, doc_types: [brp], count: 1, rules: [not_expired] }
";
        assert!(parse_pack(yaml).is_ok());
    }

    /// Builds an expected requirement; keeps the full-pack tests below readable.
    fn req(
        id: &str,
        label: &str,
        doc_types: &[DocType],
        count: u32,
        optional: bool,
        rules: &[Rule],
    ) -> Requirement {
        Requirement {
            id: id.to_string(),
            label: label.to_string(),
            doc_types: doc_types.to_vec(),
            count,
            optional,
            rules: rules.to_vec(),
        }
    }

    #[test]
    fn uk_visa_pack_loads_and_matches_spec() {
        use DocType::*;
        let expected = Pack {
            id: "uk-visa".to_string(),
            name: "UK visa application".to_string(),
            requirements: vec![
                req(
                    "passport",
                    "Passport",
                    &[Passport],
                    1,
                    false,
                    &[Rule::NotExpired, Rule::MostRecent, Rule::NameMatchesOwner],
                ),
                req(
                    "right_to_work",
                    "Right to live and work (e-visa share code or BRP)",
                    &[Evisa, Brp],
                    1,
                    false,
                    &[Rule::NotExpired, Rule::MostRecent, Rule::NameMatchesOwner],
                ),
                req(
                    "p60",
                    "P60 for the latest complete tax year",
                    &[P60],
                    1,
                    false,
                    &[Rule::LatestTaxYear, Rule::NameMatchesOwner],
                ),
                req(
                    "payslips",
                    "Payslips, last 3 months",
                    &[Payslip],
                    3,
                    false,
                    &[
                        Rule::CoversLastMonths(3),
                        Rule::ConsecutiveMonths,
                        Rule::NameMatchesOwner,
                    ],
                ),
                req(
                    "bank_statements",
                    "Bank statements, last 3 months",
                    &[BankStatement],
                    1,
                    false,
                    &[Rule::CoversLastMonths(3), Rule::NameMatchesOwner],
                ),
                req(
                    "proof_of_address",
                    "Proof of address (utility or council tax bill)",
                    &[UtilityBill, CouncilTaxBill],
                    1,
                    false,
                    &[Rule::MaxAgeDays(90), Rule::NameMatchesOwner],
                ),
            ],
        };
        assert_eq!(load_pack(&repo_pack("uk-visa.yaml")).unwrap(), expected);
    }

    #[test]
    fn rental_pack_loads_and_matches_spec() {
        use DocType::*;
        let expected = Pack {
            id: "rental".to_string(),
            name: "Rental application".to_string(),
            requirements: vec![
                req(
                    "photo_id",
                    "Photo ID (passport or driving licence)",
                    &[Passport, DrivingLicence],
                    1,
                    false,
                    &[Rule::NotExpired, Rule::MostRecent, Rule::NameMatchesOwner],
                ),
                req(
                    "right_to_rent",
                    "Right to rent check (gov.uk share code)",
                    &[RightToRent],
                    1,
                    false,
                    &[Rule::NotExpired, Rule::MostRecent, Rule::NameMatchesOwner],
                ),
                req(
                    "payslips",
                    "Payslips, last 3 months",
                    &[Payslip],
                    3,
                    false,
                    &[Rule::CoversLastMonths(3), Rule::NameMatchesOwner],
                ),
                req(
                    "employment_letter",
                    "Employment letter",
                    &[EmploymentLetter],
                    1,
                    true,
                    &[Rule::MostRecent, Rule::NameMatchesOwner],
                ),
                req(
                    "bank_statements",
                    "Bank statements, last 3 months",
                    &[BankStatement],
                    1,
                    false,
                    &[Rule::CoversLastMonths(3), Rule::NameMatchesOwner],
                ),
                req(
                    "proof_of_address",
                    "Proof of address",
                    &[UtilityBill, CouncilTaxBill],
                    1,
                    false,
                    &[Rule::MaxAgeDays(90), Rule::NameMatchesOwner],
                ),
            ],
        };
        assert_eq!(load_pack(&repo_pack("rental.yaml")).unwrap(), expected);
    }
}
