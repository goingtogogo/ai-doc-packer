//! What the model sees of each tool: name, description and JSON schema.

use serde_json::{Value, json};

use crate::agent::tools::{
    CHECK_PACK, CLASSIFY_DOCUMENT, EXCERPT_CHARS, PROPOSE_PACK, READ_DOCUMENT, SEARCH_DOCUMENTS,
    UNDO_LAST_APPLY,
};
use crate::types::DocType;

/// Each tool's name, description and JSON schema, in the order the prompt lists them.
pub fn definitions() -> Vec<(&'static str, String, Value)> {
    let doc_types: Vec<&str> = DocType::ALL.iter().map(|t| t.as_str()).collect();
    let date = json!({ "type": "string", "description": "YYYY-MM-DD" });
    let id = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["id"],
        "properties": { "id": { "type": "string" } }
    });
    let item = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["requirement_id", "doc_ids", "rationale"],
        "properties": {
            "requirement_id": { "type": "string" },
            "doc_ids": { "type": "array", "items": { "type": "string" } },
            "rationale": { "type": "string" }
        }
    });
    let pack_id = json!({ "type": "string", "description": "A pack id, e.g. uk-visa" });
    let pack_types = json!({
        "type": "array",
        "description": "For a custom pack: the document types, one slot each",
        "items": { "type": "string", "enum": doc_types }
    });
    let files = json!({
        "type": "array",
        "description": "Ids of the exact documents the user asked for by name or description, \
                        one slot each, whatever their type. One whose check fails goes in too, \
                        with a warning. Give no item for them",
        "items": { "type": "string" }
    });
    vec![
        (
            SEARCH_DOCUMENTS,
            "Find the user's classified documents. Every filter is optional. Returns ids \
             and fields, never document text or file names."
                .to_string(),
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "doc_types": { "type": "array", "items": { "type": "string", "enum": doc_types } },
                    "text": { "type": "string", "description": "Words to find in the issuer, person, document text or file name. For a file name the user typed, that name alone. `name_match` lists the words that are in a document's file name; `whole_name` marks a document whose whole file name this is" },
                    "date_range": {
                        "type": "object",
                        "additionalProperties": false,
                        "description": "Keeps documents with any date in the range",
                        "properties": { "from": date, "to": date }
                    },
                    "person": { "type": "string", "description": "Part of the person's name" }
                }
            }),
        ),
        (
            READ_DOCUMENT,
            format!("One document's fields and the first {EXCERPT_CHARS} characters of its text."),
            id.clone(),
        ),
        (
            CLASSIFY_DOCUMENT,
            "Classify one document again, when its label looks wrong or unsure. Returns \
             the new fields."
                .to_string(),
            id,
        ),
        (
            CHECK_PACK,
            "Run the deterministic rules for a pack (pack_id, or doc_types for a custom \
             pack, and files for exact documents). Without items: what the rules alone pick for each slot. With items: \
             the rule results for that choice. A `fail` is final."
                .to_string(),
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "pack_id": pack_id,
                    "doc_types": pack_types,
                    "files": files,
                    "items": { "type": "array", "items": item }
                }
            }),
        ),
        (
            PROPOSE_PACK,
            "Show the plan to the user: one item per requirement of the pack (pack_id, or \
             doc_types for a custom pack), and files for exact documents. Nothing is copied until the user clicks Apply."
                .to_string(),
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["items"],
                "properties": {
                    "pack_id": pack_id,
                    "doc_types": pack_types,
                    "files": files,
                    "items": { "type": "array", "items": item },
                    "target": { "type": "string", "description": "The folder the user named, if any" }
                }
            }),
        ),
        (
            UNDO_LAST_APPLY,
            "Propose undoing the last Apply or Export: it removes the copies or the PDF it made \
             (unchanged ones only) once the user confirms. Only when the \
             user has asked for it in this message."
                .to_string(),
            json!({ "type": "object", "additionalProperties": false, "properties": {} }),
        ),
    ]
}
