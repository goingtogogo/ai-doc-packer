//! Each tool's arguments, as the model sends them.

use chrono::NaiveDate;
use serde::Deserialize;

use crate::planner::PlanDoc;
use crate::rules::plain_words;
use crate::types::DocType;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NoArgs {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IdArgs {
    pub(super) id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CheckArgs {
    #[serde(default)]
    pub(super) pack_id: Option<String>,
    #[serde(default)]
    pub(super) doc_types: Option<Vec<DocType>>,
    #[serde(default)]
    pub(super) files: Vec<String>,
    #[serde(default)]
    pub(super) items: Option<Vec<ProposedItem>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProposeArgs {
    #[serde(default)]
    pub(super) pack_id: Option<String>,
    #[serde(default)]
    pub(super) doc_types: Option<Vec<AskedType>>,
    /// The exact documents the user asked for: a slot each.
    #[serde(default)]
    pub(super) files: Vec<AskedFile>,
    /// Slots to leave empty because the user asked for it.
    #[serde(default)]
    pub(super) leave_out: Vec<String>,
    /// Older prompts filled every slot themselves. No longer offered to the model.
    #[serde(default)]
    pub(super) items: Option<Vec<ProposedItem>>,
    #[serde(default)]
    pub(super) target: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ChangeArgs {
    #[serde(default)]
    pub(super) put_in: Vec<PutInType>,
    #[serde(default)]
    pub(super) files: Vec<PutInFile>,
    /// Slots, document types or ids: models use all three.
    #[serde(default)]
    pub(super) take_out: Vec<String>,
}

/// Whether a paper goes next to what its slot holds or takes its place. The model says it:
/// guessed from the user's words, "add" and "instead" were read for the wrong paper.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum How {
    Add,
    Swap,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PutInType {
    pub(super) doc_type: AskedType,
    pub(super) how: How,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PutInFile {
    pub(super) id: String,
    pub(super) user_words: String,
    pub(super) how: How,
}

/// A document type, or "photo ID": people ask for "ID", which is no type of its own.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(untagged)]
pub(super) enum AskedType {
    PhotoId(PhotoId),
    Type(DocType),
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PhotoId {
    PhotoId,
}

/// An exact file, with the user's own words for it. Older prompts sent the id alone.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum AskedFile {
    Id(String),
    Quoted { id: String, user_words: String },
}

impl AskedFile {
    pub(super) fn id(&self) -> &str {
        match self {
            AskedFile::Id(id) | AskedFile::Quoted { id, .. } => id,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProposedItem {
    pub(super) requirement_id: String,
    pub(super) doc_ids: Vec<String>,
    #[serde(default)]
    pub(super) rationale: String,
}

/// `search_documents` arguments. Every filter is optional; no filter lists everything.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SearchArgs {
    #[serde(default)]
    pub(super) doc_types: Option<Vec<AskedType>>,
    /// Matched, ignoring case, against the issuer, the person, the document text and the
    /// file name. Only ids and fields come back, never the text or name it matched.
    #[serde(default)]
    pub(super) text: Option<String>,
    #[serde(default)]
    pub(super) date_range: Option<DateRange>,
    #[serde(default)]
    pub(super) person: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DateRange {
    #[serde(default)]
    pub(super) from: Option<NaiveDate>,
    #[serde(default)]
    pub(super) to: Option<NaiveDate>,
}

impl SearchArgs {
    /// The types to list, with `photo_id` as the two types it stands for.
    pub(super) fn types(&self) -> Vec<DocType> {
        self.doc_types
            .iter()
            .flatten()
            .flat_map(|asked| match asked {
                AskedType::PhotoId(_) => vec![DocType::Passport, DocType::DrivingLicence],
                AskedType::Type(doc_type) => vec![*doc_type],
            })
            .collect()
    }

    pub(super) fn has_text(&self) -> bool {
        non_empty(&self.text).is_some()
    }

    /// The words of `text` that are in one of the document's file names. Whole words only:
    /// "signed" must not find `lease-unsigned.pdf`.
    pub(super) fn words_in_name(&self, names: &[String]) -> Vec<String> {
        let in_names: Vec<String> = names.iter().flat_map(|name| plain_words(name)).collect();
        let mut words = plain_words(self.text.as_deref().unwrap_or_default());
        words.retain(|word| in_names.contains(word));
        words
    }

    /// True when `text` is the whole name of one of the document's files.
    pub(super) fn is_whole_name(&self, names: &[String]) -> bool {
        let words = plain_words(self.text.as_deref().unwrap_or_default());
        !words.is_empty() && names.iter().any(|name| plain_words(name) == words)
    }

    pub(super) fn matches(&self, doc: &PlanDoc, names: &[String]) -> bool {
        self.is_for_person(doc) && self.matches_apart_from_person(doc, names)
    }

    /// A document that names nobody, such as a receipt, may still be this person's.
    fn is_for_person(&self, doc: &PlanDoc) -> bool {
        match (non_empty(&self.person), &doc.fields.person_name) {
            (Some(person), Some(name)) => is_person(name, person),
            _ => true,
        }
    }

    /// True when the document's name shares a word with `person`: "MR J FIXTURE".
    pub(super) fn is_for_a_similar_name(&self, doc: &PlanDoc) -> bool {
        let person = plain_words(self.person.as_deref().unwrap_or_default());
        let name = plain_words(doc.fields.person_name.as_deref().unwrap_or_default());
        person.iter().any(|word| name.contains(word))
    }

    pub(super) fn matches_apart_from_person(&self, doc: &PlanDoc, names: &[String]) -> bool {
        let fields = &doc.fields;
        let types = self.types();
        if !types.is_empty() && !types.contains(&fields.doc_type) {
            return false;
        }
        if let Some(text) = non_empty(&self.text) {
            let found = [
                fields.issuer.as_deref(),
                fields.person_name.as_deref(),
                Some(doc.text.as_str()),
            ]
            .into_iter()
            .flatten()
            .any(|haystack| contains_ignoring_case(haystack, text));
            // "filled form" finds a form saved as `application (filled).pdf`: one word is
            // only in its name, the other only in its text.
            let in_name = self.words_in_name(names);
            let every_word = !in_name.is_empty() && {
                let in_text = plain_words(&doc.text);
                plain_words(text)
                    .iter()
                    .all(|word| in_name.contains(word) || in_text.contains(word))
            };
            if !found && !every_word {
                return false;
            }
        }
        if let Some(range) = &self.date_range {
            // A document is in range when any of its dates is. One with no dates is not.
            let dates = [
                fields.issue_date,
                fields.expiry_date,
                fields.period_start,
                fields.period_end,
            ];
            let in_range = dates.into_iter().flatten().any(|date| {
                range.from.is_none_or(|from| date >= from) && range.to.is_none_or(|to| date <= to)
            });
            if !in_range {
                return false;
            }
        }
        true
    }
}

/// Passports print the surname first, so "Jordan Fixture" must find "FIXTURE, JORDAN".
fn is_person(name: &str, person: &str) -> bool {
    let words = plain_words(name);
    let every_word = plain_words(person).iter().all(|word| words.contains(word));
    every_word || contains_ignoring_case(name, person)
}

pub(super) fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

pub(super) fn contains_ignoring_case(haystack: &str, needle: &str) -> bool {
    haystack.to_lowercase().contains(&needle.to_lowercase())
}
