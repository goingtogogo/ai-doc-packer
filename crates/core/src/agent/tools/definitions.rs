//! What the model sees of each tool: name, description and JSON schema.

use serde_json::{Value, json};

use crate::agent::tools::{
    CHANGE_PACK, CHECK_PACK, CLASSIFY_DOCUMENT, EXCERPT_CHARS, PROPOSE_PACK, READ_DOCUMENT,
    SEARCH_DOCUMENTS, UNDO_LAST_APPLY,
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
    let pack_id = json!({ "type": "string", "description": "`uk-visa` or `rental`, or the pack_id in the message" });
    let pack_types = json!({
        "type": "array",
        "description": "For a custom pack: the document types, one slot each",
        "items": { "type": "string", "enum": doc_types }
    });
    let types_or_id: Vec<&str> = std::iter::once("photo_id")
        .chain(doc_types.iter().copied())
        .collect();
    let asked_types = json!({
        "type": "array",
        "description": "For a custom pack: every kind of document the user listed. `photo_id` \
                        is for the word \"ID\" only: for \"my passport\" give `passport`",
        "items": { "type": "string", "enum": types_or_id }
    });
    let files = json!({
        "type": "array",
        "description": "Ids of the exact documents the user asked for by name or description, \
                        such as \"my old passport\". Leave empty if they named none. \
                        One whose check fails goes in too, with a warning",
        "items": { "type": "string" }
    });
    let asked_files = json!({
        "type": "array",
        "description": "Only the exact documents the user asked for, such as \"my old passport\". \
                        Leave empty if they asked for the pack only: the rules choose its files",
        "items": {
            "type": "object",
            "additionalProperties": false,
            "required": ["user_words", "id"],
            "properties": {
                "user_words": {
                    "type": "string",
                    "description": "The user's own words for this file, copied from their message"
                },
                "id": { "type": "string" }
            }
        }
    });
    let how = json!({
        "type": "string",
        "enum": ["add", "swap"],
        "description": "`add`: next to what is there. `swap`: in place of what is there"
    });
    let mut put_in_files = asked_files.clone();
    put_in_files["items"]["required"] = json!(["user_words", "id", "how"]);
    put_in_files["items"]["properties"]["how"] = how.clone();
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
                    "doc_types": { "type": "array", "items": { "type": "string", "enum": types_or_id } },
                    "text": { "type": "string", "description": "Words to find in the issuer, person, document text or file name. For a file name the user typed, that name alone. `name_match` lists the words that are in a document's file name; `whole_name` marks a document whose whole file name this is" },
                    "date_range": {
                        "type": "object",
                        "additionalProperties": false,
                        "description": "Keeps documents with any date in the range",
                        "properties": { "from": date, "to": date }
                    },
                    "person": { "type": "string", "description": "The person's name, in any word order" }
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
            "Show which files the rules choose for a pack, and what is missing. For questions \
             about a pack. To build one, call propose_pack instead."
                .to_string(),
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "pack_id": pack_id,
                    "doc_types": pack_types,
                    "files": files
                }
            }),
        ),
        (
            PROPOSE_PACK,
            "Build the pack and show the plan to the user. The rules choose the files, so give \
             only the pack, and the exact files the user asked for, if any. Call it once per \
             message: it finishes the job. Nothing is copied until the user clicks Apply."
                .to_string(),
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "pack_id": pack_id,
                    "doc_types": asked_types,
                    "files": asked_files.clone(),
                    "leave_out": {
                        "type": "array",
                        "description": "What the user does not want in the pack: for \"without the P60\", `p60`",
                        "items": { "type": "string" }
                    },
                    "target": { "type": "string", "description": "The folder the user named, if any" }
                }
            }),
        ),
        (
            CHANGE_PACK,
            "Change the plan that is on the user's screen. Give only what they want different: \
             everything else stays. For \"add my council tax bill too\": put_in \
             [{\"doc_type\": \"council_tax_bill\", \"how\": \"add\"}], no take_out. For \"my council \
             tax bill instead of the energy bill, and no P60\": put_in [{\"doc_type\": \
             \"council_tax_bill\", \"how\": \"swap\"}], take_out [\"utility_bill\", \"p60\"]. \
             Call it once with every change: it finishes the job."
                .to_string(),
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "put_in": {
                        "type": "array",
                        "description": "Kinds of document to put in. The rules choose the file",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["doc_type", "how"],
                            "properties": {
                                "doc_type": { "type": "string", "enum": types_or_id },
                                "how": how
                            }
                        }
                    },
                    "take_out": {
                        "type": "array",
                        "description": "What to take out: a document type, a slot or an id from the plan",
                        "items": { "type": "string" }
                    },
                    "files": put_in_files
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
