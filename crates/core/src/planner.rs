//! Plans: the documents an agent may offer and the plan it proposes.

use std::collections::HashSet;

use crate::db::{DbError, IndexDb};
use crate::extract::{Page, extraction_version, joined_text};
use crate::types::DocumentFields;

/// One classified document the planner may offer, under a short id.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanDoc {
    /// What the model calls the document: `d1`, `d2`, ... Short, so the model copies it
    /// back without mistakes, and never a path or file name.
    pub id: String,
    /// The file's BLAKE3 hash, which maps a plan item back to its file.
    pub hash: String,
    pub fields: DocumentFields,
    /// The extracted text. Searched by `search_index`, but only `get_document` sends any
    /// of it, cut to `tools::EXCERPT_CHARS`.
    pub text: String,
    /// Some page was read by the vision model: a scan or a photo. Of a scan and its PDF,
    /// verify keeps the PDF.
    pub transcribed: bool,
}

/// One item of a proposed plan: the documents chosen for one requirement.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanItem {
    pub requirement_id: String,
    /// The ids the model gave, as in `PlanDoc::id`.
    pub doc_ids: Vec<String>,
    /// The same documents' hashes, in the same order.
    pub hashes: Vec<String>,
    /// The model's one-sentence reason, shown on the Plan card (spec §7.6).
    pub rationale: String,
}

/// The model's proposal. Not yet verified: the verify step re-runs the rules on it.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub items: Vec<PlanItem>,
    /// How many model turns it took, 1 to `MAX_TURNS`.
    pub turns: u32,
}

/// One document per classified content of the latest run, in path order so ids are stable
/// across runs. Text comes from the extraction cache.
pub fn load_documents(db: &IndexDb) -> Result<Vec<PlanDoc>, DbError> {
    let mut files = db.current_files()?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let version = extraction_version();

    let mut documents = Vec::new();
    let mut seen_hashes = HashSet::new();
    for file in files {
        if !seen_hashes.insert(file.hash.clone()) {
            continue;
        }
        let Some(classification) = db.classification(&file.hash)? else {
            continue;
        };
        let pages = db.extraction(&file.hash, &version)?.unwrap_or_default();
        documents.push(PlanDoc {
            id: format!("d{}", documents.len() + 1),
            hash: file.hash,
            fields: classification.fields,
            text: joined_text(&pages),
            transcribed: pages
                .iter()
                .any(|page| matches!(page, Page::Transcribed { .. })),
        });
    }
    Ok(documents)
}

/// Documents, a pack and scripted turns shared by the agent and verify tests.
#[cfg(test)]
pub(crate) mod fixtures {
    use chrono::NaiveDate;

    use super::*;
    use crate::packs::{Pack, parse_pack};
    use crate::provider::{ChatResponse, FinishReason, MockStep, ToolCall, Usage};
    use crate::rules::OwnerProfile;
    use crate::types::DocType;

    pub const PACK_YAML: &str = "
id: test
name: Test pack
requirements:
  - id: passport
    label: Passport
    doc_types: [passport]
    count: 1
    rules: [not_expired, name_matches_owner]
  - id: payslips
    label: Payslips, last 3 months
    doc_types: [payslip]
    count: 3
    rules: [{ covers_last_months: 3 }]
";

    pub fn pack() -> Pack {
        parse_pack(PACK_YAML).unwrap()
    }

    pub fn owner() -> OwnerProfile {
        OwnerProfile {
            name: "Alex Example".into(),
            aliases: Vec::new(),
        }
    }

    pub fn as_of() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 4, 10).unwrap()
    }

    pub fn date(text: &str) -> Option<NaiveDate> {
        Some(NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap())
    }

    pub fn fields(doc_type: DocType) -> DocumentFields {
        DocumentFields {
            doc_type,
            confidence: 0.9,
            person_name: Some("Alex Example".into()),
            issue_date: None,
            expiry_date: None,
            period_start: None,
            period_end: None,
            issuer: None,
            evidence: Some("classifier quote".into()),
        }
    }

    /// d1 a passport, d2 to d4 three payslips (January to March 2026).
    pub fn documents() -> Vec<PlanDoc> {
        let mut passport = fields(DocType::Passport);
        passport.expiry_date = date("2030-01-01");
        passport.issuer = Some("HM Passport Office".into());
        let mut docs = vec![PlanDoc {
            id: "d1".into(),
            hash: "hash-passport".into(),
            fields: passport,
            text: "PASSPORT text of d1".into(),
            transcribed: false,
        }];
        for (n, month) in ["01", "02", "03"].iter().enumerate() {
            let mut payslip = fields(DocType::Payslip);
            payslip.period_start = date(&format!("2026-{month}-01"));
            payslip.period_end = date(&format!("2026-{month}-28"));
            payslip.issuer = Some("Example Ltd".into());
            docs.push(PlanDoc {
                id: format!("d{}", n + 2),
                hash: format!("hash-payslip-{month}"),
                fields: payslip,
                text: format!("Payslip for month {month}"),
                transcribed: false,
            });
        }
        docs
    }

    pub fn call(id: &str, name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
        }
    }

    /// One model turn: some text (the mock streams it, so a cancel can land) and calls.
    pub fn turn(content: &str, calls: Vec<ToolCall>) -> MockStep {
        let finish_reason = if calls.is_empty() {
            FinishReason::Stop
        } else {
            FinishReason::ToolCalls
        };
        MockStep::Reply(ChatResponse {
            content: content.into(),
            tool_calls: calls,
            usage: Usage {
                input_tokens: 200,
                output_tokens: 40,
                estimated: false,
            },
            finish_reason,
            latency_ms: 15,
            ttft_ms: Some(3),
        })
    }

    pub const GOOD_PLAN: &str = r#"{"items": [
        {"requirement_id": "passport", "doc_ids": ["d1"], "rationale": "Valid passport."},
        {"requirement_id": "payslips", "doc_ids": ["d2", "d3", "d4"], "rationale": "Last three months."}
    ]}"#;
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;
    use crate::classify::Classification;
    use crate::types::DocType;

    fn classification(doc_type: DocType) -> Classification {
        Classification {
            fields: fields(doc_type),
            fallback_level: 0,
            model: "test-model".into(),
            prompt_version: Some("classify-v1".into()),
            by_hand: false,
        }
    }

    #[test]
    fn documents_load_in_path_order_one_per_hash_classified_only() {
        let dir = tempfile::tempdir().unwrap();
        // b and c hold the same bytes: one document. d is never classified.
        std::fs::write(dir.path().join("a.pdf"), "passport bytes").unwrap();
        std::fs::write(dir.path().join("b.pdf"), "payslip bytes").unwrap();
        std::fs::write(dir.path().join("c.pdf"), "payslip bytes").unwrap();
        std::fs::write(dir.path().join("d.pdf"), "unclassified bytes").unwrap();
        let mut db = IndexDb::open_in_memory().unwrap();
        db.reindex(&[dir.path()]).unwrap();
        let mut files = db.current_files().unwrap();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let (a, b) = (files[0].hash.clone(), files[1].hash.clone());
        db.store_classification(&a, &classification(DocType::Passport))
            .unwrap();
        db.store_classification(&b, &classification(DocType::Payslip))
            .unwrap();
        db.store_extraction(
            &a,
            &extraction_version(),
            &[
                Page::Text("page one".into()),
                Page::NoTextLayer,
                Page::Text("page three".into()),
            ],
        )
        .unwrap();
        // An extraction by an older version is not read.
        db.store_extraction(&b, "old-version", &[Page::Text("stale".into())])
            .unwrap();

        let documents = load_documents(&db).unwrap();

        assert_eq!(documents.len(), 2);
        assert_eq!(documents[0].id, "d1");
        assert_eq!(documents[0].hash, a);
        assert_eq!(documents[0].fields.doc_type, DocType::Passport);
        assert_eq!(documents[0].text, "page one\n\npage three");
        assert_eq!(documents[1].id, "d2");
        assert_eq!(documents[1].hash, b);
        assert_eq!(documents[1].text, "");
    }

    #[test]
    fn documents_carry_the_type_set_by_hand() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.pdf"), "statement bytes").unwrap();
        let mut db = IndexDb::open_in_memory().unwrap();
        db.reindex(&[dir.path()]).unwrap();
        let hash = db.current_files().unwrap()[0].hash.clone();
        db.store_classification(&hash, &classification(DocType::Passport))
            .unwrap();
        db.set_user_type(&hash, DocType::BankStatement).unwrap();

        let documents = load_documents(&db).unwrap();

        assert_eq!(documents[0].fields.doc_type, DocType::BankStatement);
    }
}
