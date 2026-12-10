//! Document types shared by classify, packs and rules (spec §7.3).
//!
//! Defined once here so the rule engine (week 1) and the classifier's structured
//! output (week 2) agree on names: the serde names below are the wire format.

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

/// What kind of document a file is. The snake_case names are what packs, the
/// classifier JSON and the CLI `--json` output all use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocType {
    Passport,
    DrivingLicence,
    Evisa,
    Brp,
    /// The gov.uk "Prove your right to rent" share code / check result. A passport or
    /// BRP alone does not prove right to rent (owner decision, 2026-12-09).
    RightToRent,
    P60,
    P45,
    Payslip,
    BankStatement,
    UtilityBill,
    CouncilTaxBill,
    TenancyAgreement,
    EmploymentLetter,
    Other,
}

impl DocType {
    /// Every variant, in spec order. Used to list valid names in error messages.
    pub const ALL: [DocType; 14] = [
        DocType::Passport,
        DocType::DrivingLicence,
        DocType::Evisa,
        DocType::Brp,
        DocType::RightToRent,
        DocType::P60,
        DocType::P45,
        DocType::Payslip,
        DocType::BankStatement,
        DocType::UtilityBill,
        DocType::CouncilTaxBill,
        DocType::TenancyAgreement,
        DocType::EmploymentLetter,
        DocType::Other,
    ];

    /// The snake_case name, the same string serde reads and writes.
    pub fn as_str(self) -> &'static str {
        match self {
            DocType::Passport => "passport",
            DocType::DrivingLicence => "driving_licence",
            DocType::Evisa => "evisa",
            DocType::Brp => "brp",
            DocType::RightToRent => "right_to_rent",
            DocType::P60 => "p60",
            DocType::P45 => "p45",
            DocType::Payslip => "payslip",
            DocType::BankStatement => "bank_statement",
            DocType::UtilityBill => "utility_bill",
            DocType::CouncilTaxBill => "council_tax_bill",
            DocType::TenancyAgreement => "tenancy_agreement",
            DocType::EmploymentLetter => "employment_letter",
            DocType::Other => "other",
        }
    }

    /// Looks up a type by its snake_case name. `None` for anything unknown, so callers
    /// can build their own error with context (e.g. which pack requirement used it).
    pub fn from_name(name: &str) -> Option<DocType> {
        DocType::ALL.into_iter().find(|t| t.as_str() == name)
    }
}

/// The fields the classifier extracts from one document (spec §7.3).
/// At `fallback_level` 3 (heuristic classifier) only `doc_type`, `confidence` and
/// `evidence` are filled; every other field is `None`.
/// Missing values are `None` rather than empty strings, so rules can tell
/// "not found" apart from "found but wrong".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentFields {
    pub doc_type: DocType,
    /// Confidence in `doc_type`, 0.0 to 1.0. From the model at `fallback_level` 0 to 2.
    /// At level 3 the heuristic classifier sets it on its own scale, at most 0.9.
    pub confidence: f64,
    pub person_name: Option<String>,
    /// Dates are ISO `YYYY-MM-DD` on the wire.
    pub issue_date: Option<NaiveDate>,
    pub expiry_date: Option<NaiveDate>,
    pub period_start: Option<NaiveDate>,
    pub period_end: Option<NaiveDate>,
    pub issuer: Option<String>,
    /// Short quote or reason the model gives for its answer. At `fallback_level` 3 it is
    /// the heuristic's matched keywords, never document text.
    pub evidence: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_doc_type_name_round_trips_through_serde() {
        for t in DocType::ALL {
            let json = serde_json::to_string(&t).unwrap();
            assert_eq!(json, format!("\"{}\"", t.as_str()));
            let back: DocType = serde_json::from_str(&json).unwrap();
            assert_eq!(back, t);
            assert_eq!(DocType::from_name(t.as_str()), Some(t));
        }
    }

    #[test]
    fn unknown_doc_type_name_is_none() {
        assert_eq!(DocType::from_name("library_card"), None);
        assert_eq!(DocType::from_name("Passport"), None);
    }

    #[test]
    fn document_fields_parse_the_spec_example() {
        // The example from spec §7.3, verbatim.
        let json = r#"{
            "doc_type": "p60",
            "confidence": 0.93,
            "person_name": "Alex Example",
            "issue_date": "2025-05-20",
            "expiry_date": null,
            "period_start": "2024-04-06",
            "period_end": "2025-04-05",
            "issuer": "HMRC",
            "evidence": "Title 'P60 End of Year Certificate', tax year 2024 to 2025"
        }"#;
        let f: DocumentFields = serde_json::from_str(json).unwrap();
        assert_eq!(f.doc_type, DocType::P60);
        assert_eq!(f.person_name.as_deref(), Some("Alex Example"));
        assert_eq!(f.issue_date, NaiveDate::from_ymd_opt(2025, 5, 20));
        assert_eq!(f.expiry_date, None);
        assert_eq!(f.period_end, NaiveDate::from_ymd_opt(2025, 4, 5));
        assert_eq!(f.issuer.as_deref(), Some("HMRC"));
    }

    #[test]
    fn document_fields_reject_an_unknown_doc_type() {
        let json = r#"{"doc_type": "library_card", "confidence": 0.5,
            "person_name": null, "issue_date": null, "expiry_date": null,
            "period_start": null, "period_end": null, "issuer": null, "evidence": null}"#;
        assert!(serde_json::from_str::<DocumentFields>(json).is_err());
    }
}
