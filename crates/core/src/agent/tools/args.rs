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
    pub(super) doc_types: Option<Vec<DocType>>,
    /// Ids of the exact documents the user asked for: a slot each.
    #[serde(default)]
    pub(super) files: Vec<String>,
    pub(super) items: Vec<ProposedItem>,
    #[serde(default)]
    pub(super) target: Option<String>,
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
    pub(super) doc_types: Option<Vec<DocType>>,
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
        let fields = &doc.fields;
        if let Some(types) = &self.doc_types
            && !types.is_empty()
            && !types.contains(&fields.doc_type)
        {
            return false;
        }
        if let Some(person) = non_empty(&self.person)
            && !contains_ignoring_case(fields.person_name.as_deref().unwrap_or(""), person)
        {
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

pub(super) fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

pub(super) fn contains_ignoring_case(haystack: &str, needle: &str) -> bool {
    haystack.to_lowercase().contains(&needle.to_lowercase())
}
