//! Pack YAML (spec §5). Read into loose structs, then validated by hand, so every mistake
//! in a hand-written pack names its requirement and says how to fix it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_yaml_ng::Value;

use crate::types::DocType;

mod catalog;

pub use catalog::{CUSTOM_PACK_ID, DOC_TYPES_FILE, DocTypeRules, Packs};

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
    /// Holds one exact file the user asked for, not whatever fits `doc_types`.
    pub by_file: bool,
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

    #[error("pack id `{id}` may only hold a-z, 0-9 and `-`")]
    BadPackId { id: String },

    #[error("unknown pack `{id}` in {} (available: {available})", dir.display())]
    UnknownPack {
        id: String,
        dir: PathBuf,
        available: String,
    },

    #[error("pack `{id}` is not valid: {source}")]
    InvalidPack { id: String, source: Box<PackError> },

    #[error("{} has `id: {id}`; it must match the file name", path.display())]
    IdMismatch { path: PathBuf, id: String },

    #[error("document type `{doc_type}` has no default rules in {DOC_TYPES_FILE}")]
    NoDefaults { doc_type: String },

    #[error(
        "a pack can't pick `{doc_type}` files by type, as any such file would fit; ask in \
         the chat for the exact files you want"
    )]
    NeedsExactFile { doc_type: String },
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
        by_file: false,
        rules,
    })
}

/// Turns one entry of a `rules:` list into a `Rule`.
pub(crate) fn parse_rule(requirement: &str, value: &Value) -> Result<Rule, PackError> {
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

pub(crate) fn valid_doc_types() -> String {
    let names: Vec<&str> = DocType::ALL.iter().map(|t| t.as_str()).collect();
    names.join(", ")
}

#[cfg(test)]
mod tests;
