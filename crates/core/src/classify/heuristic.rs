//! Heuristic classifier: filename plus keyword rules, no network (spec §7, fallback chain).
//!
//! It runs when both models fail (`fallback_level` 3) and on every eval run as the floor
//! that model numbers are compared against. So it must be predictable: the same input
//! always gives the same answer, and it never claims more confidence than a model would.
//!
//! How it scores: each `DocType` has "title" phrases (what the document calls itself, or
//! what people name the file) and "clue" phrases (things the document usually contains).
//! A title found in the text or the filename is strong evidence; a clue is weak evidence.
//! A type's titles count at most once in the text and once in the filename, so a long
//! title list (or one phrase nested in another) cannot add up to more than one hit.
//! Documents name themselves at the top, so the type whose title comes first, near the
//! start of the text, gets a heading bonus; a passing mention further down does not.
//! The type with the highest score wins. It only fills `doc_type`, `confidence` and
//! `evidence`: dates, names and issuers are left to the model.

use crate::types::{DocType, DocumentFields};

/// Points for a type's title found anywhere in the document text.
const TITLE_WEIGHT: u32 = 3;
/// Extra points for the type whose title appears first, if it starts within
/// `HEADING_CHARS` of the start of the text: that is where documents name themselves.
const HEADING_BONUS: u32 = 3;
/// How far into the normalized text a title still counts as the heading. Long enough for
/// "united kingdom of great britain and northern ireland passport" (61 characters).
const HEADING_CHARS: usize = 80;
/// Points for a title phrase found in the filename. Same as the text: people usually name
/// files after what the document is ("p60-2025.pdf", "passport scan.jpg").
const FILE_WEIGHT: u32 = 3;
/// Points for a clue phrase found in the document text or the filename. Clues count in
/// the filename too, so a vague name like "statement.pdf" still gets a weak answer.
const CLUE_WEIGHT: u32 = 1;
/// The heuristic never reports more than this, so a model answer always looks more sure.
const MAX_CONFIDENCE: f64 = 0.9;

/// The keyword rules for one document type. Phrases are lowercase plain words; they are
/// matched on whole words, so "p45" does not match "ap450" and "lease" not "please".
/// Whole-word matching also means plurals and spelling variants need their own entry.
struct Rule {
    doc_type: DocType,
    titles: &'static [&'static str],
    clues: &'static [&'static str],
}

/// One rule per type, in spec order. On a tied score the earlier rule wins, so the order
/// only matters for ties.
///
/// Phrases that two types share (e.g. "share code" on both eVisa and right-to-rent pages)
/// are clues, not titles, so they cannot decide the answer on their own.
const RULES: &[Rule] = &[
    Rule {
        doc_type: DocType::Passport,
        titles: &["passport"],
        clues: &[
            "passport no",
            "passport number",
            "nationality",
            "date of expiry",
        ],
    },
    Rule {
        doc_type: DocType::DrivingLicence,
        titles: &[
            "driving licence",
            "driving license",
            "drivers licence",
            "drivers license",
            "driver licence",
            "driver license",
            "dvla",
        ],
        clues: &["licence number", "categories", "provisional"],
    },
    Rule {
        doc_type: DocType::Evisa,
        titles: &["evisa", "e visa", "immigration status"],
        clues: &["share code", "permission to stay", "right to work", "ukvi"],
    },
    Rule {
        doc_type: DocType::Brp,
        titles: &["biometric residence permit", "residence permit", "brp"],
        clues: &["card number", "type of permit", "place of issue"],
    },
    Rule {
        doc_type: DocType::RightToRent,
        titles: &["right to rent"],
        clues: &["share code", "check result", "landlord", "follow up check"],
    },
    Rule {
        doc_type: DocType::P60,
        titles: &["p60", "end of year certificate"],
        clues: &["tax year", "total for year", "employer paye reference"],
    },
    Rule {
        doc_type: DocType::P45,
        titles: &["p45", "employee leaving work"],
        clues: &["leaving date", "new employer", "employer paye reference"],
    },
    Rule {
        doc_type: DocType::Payslip,
        titles: &["payslip", "payslips", "pay slip", "pay slips", "pay advice"],
        clues: &[
            "net pay",
            "gross pay",
            "pay date",
            "pay period",
            "basic salary",
            "tax code",
            "national insurance",
        ],
    },
    Rule {
        doc_type: DocType::BankStatement,
        titles: &[
            "bank statement",
            "bank statements",
            "account statement",
            "account statements",
        ],
        clues: &[
            "statement",
            "statements",
            "sort code",
            "account number",
            "opening balance",
            "closing balance",
            "paid in",
            "paid out",
            "statement period",
        ],
    },
    Rule {
        doc_type: DocType::UtilityBill,
        titles: &[
            "utility bill",
            "utility bills",
            "energy bill",
            "electricity bill",
            "gas bill",
            "water bill",
        ],
        clues: &[
            "kwh",
            "electricity",
            "gas",
            "standing charge",
            "standing charges",
            "meter reading",
            "supply address",
            "billing period",
        ],
    },
    Rule {
        doc_type: DocType::CouncilTaxBill,
        titles: &["council tax"],
        clues: &[
            "valuation band",
            "annual charge",
            "instalments",
            "billing authority",
        ],
    },
    Rule {
        doc_type: DocType::TenancyAgreement,
        titles: &[
            "tenancy agreement",
            "assured shorthold",
            "lease agreement",
            "lease",
        ],
        clues: &[
            "tenancy",
            "landlord",
            "tenant",
            "deposit",
            "per calendar month",
        ],
    },
    Rule {
        doc_type: DocType::EmploymentLetter,
        titles: &[
            "employment letter",
            "confirmation of employment",
            "employment confirmation",
        ],
        clues: &[
            "to whom it may concern",
            "employed by",
            "annual salary",
            "permanent",
            "full time",
        ],
    },
];

/// Classifies one document from its file name and extracted text (either may be empty).
///
/// Pass the file name only, not the full path: folder names like "Tax" or "Rent" would
/// otherwise count as evidence. No match at all gives `DocType::Other` with confidence 0.
pub fn classify_heuristic(file_name: &str, text: &str) -> DocumentFields {
    let name = normalize(file_name);
    let body = normalize(text);

    let mut scores: Vec<RuleScore> = RULES.iter().map(|r| score_rule(r, &name, &body)).collect();

    // The heading bonus goes to one type only: the one whose title starts first.
    let mut heading: Option<(usize, usize)> = None; // (index into scores, position)
    for (i, rs) in scores.iter().enumerate() {
        if let Some((pos, _)) = rs.first_title {
            let earlier = match heading {
                Some((_, best_pos)) => pos < best_pos,
                None => true,
            };
            if pos < HEADING_CHARS && earlier {
                heading = Some((i, pos));
            }
        }
    }
    if let Some((i, _)) = heading {
        let rs = &mut scores[i];
        rs.score += HEADING_BONUS;
        if let Some((_, title)) = rs.first_title {
            rs.hits.insert(0, format!("'{title}' in heading"));
        }
    }

    let mut best: Option<&RuleScore> = None;
    for rs in &scores {
        // Strictly greater, so on a tie the earlier rule (spec order) keeps the win.
        let is_better = match best {
            Some(b) => rs.score > b.score,
            None => rs.score > 0,
        };
        if is_better {
            best = Some(rs);
        }
    }

    match best {
        Some(rs) => {
            // Evidence lists only our own keywords, never document text, so it is safe
            // to show in the UI next to "result from fallback".
            let evidence = format!("heuristic: {}", rs.hits.join(", "));
            fields(rs.doc_type, confidence(rs.score), Some(evidence))
        }
        None => fields(DocType::Other, 0.0, None),
    }
}

/// One rule's points, which phrases matched (for the evidence line), and where its first
/// title starts in the text (for the heading bonus).
struct RuleScore {
    doc_type: DocType,
    score: u32,
    hits: Vec<String>,
    first_title: Option<(usize, &'static str)>,
}

fn score_rule(rule: &Rule, name: &str, body: &str) -> RuleScore {
    let mut score = 0;
    let mut hits = Vec::new();

    // Titles: one hit at most per place, whichever title matched.
    let first_title = earliest_phrase(body, rule.titles);
    if let Some((_, title)) = first_title {
        score += TITLE_WEIGHT;
        hits.push(format!("'{title}' in text"));
    }
    if let Some((_, title)) = earliest_phrase(name, rule.titles) {
        score += FILE_WEIGHT;
        hits.push(format!("'{title}' in filename"));
    }

    for clue in rule.clues {
        if has_phrase(body, clue) {
            score += CLUE_WEIGHT;
            hits.push(format!("'{clue}' in text"));
        }
        if has_phrase(name, clue) {
            score += CLUE_WEIGHT;
            hits.push(format!("'{clue}' in filename"));
        }
    }

    RuleScore {
        doc_type: rule.doc_type,
        score,
        hits,
        first_title,
    }
}

/// The phrase from `phrases` that starts earliest in already-normalized `haystack`, with
/// its byte position. On the same position the longer phrase wins, so the evidence names
/// the full title ("lease agreement" rather than "lease").
fn earliest_phrase(haystack: &str, phrases: &[&'static str]) -> Option<(usize, &'static str)> {
    let mut best: Option<(usize, &'static str)> = None;
    for &phrase in phrases {
        if let Some(pos) = haystack.find(&normalize(phrase)) {
            let better = match best {
                Some((best_pos, best_phrase)) => {
                    pos < best_pos || (pos == best_pos && phrase.len() > best_phrase.len())
                }
                None => true,
            };
            if better {
                best = Some((pos, phrase));
            }
        }
    }
    best
}

/// Turns a score into 0.0..=MAX_CONFIDENCE. More evidence means more confidence, with
/// diminishing returns: one title (3 points) gives 0.5, a title in the heading plus the
/// filename (9 points) 0.75, a single clue (1 point) 0.25.
fn confidence(score: u32) -> f64 {
    let s = f64::from(score);
    (s / (s + 3.0)).min(MAX_CONFIDENCE)
}

/// Lowercases and turns every run of non-letters/digits into one space, with a space at
/// each end. Then a phrase matches on whole words with a plain `contains`, and
/// "Right-to-Rent_check.PDF" and "right to rent check" look the same.
///
/// It also splits a digit followed by a letter, so a file named "2025P60.pdf" becomes
/// "2025 p60 pdf" and "p60" matches. Only that direction: splitting a letter followed by a
/// digit would break "p60" itself into "p 60".
fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push(' ');
    let mut prev_is_digit = false;
    for c in s.chars() {
        if c.is_alphanumeric() {
            if prev_is_digit && c.is_alphabetic() {
                out.push(' ');
            }
            prev_is_digit = c.is_numeric();
            out.extend(c.to_lowercase());
        } else {
            prev_is_digit = false;
            if !out.ends_with(' ') {
                out.push(' ');
            }
        }
    }
    if !out.ends_with(' ') {
        out.push(' ');
    }
    out
}

/// True if `phrase` appears in already-normalized `haystack` as whole words.
fn has_phrase(haystack: &str, phrase: &str) -> bool {
    haystack.contains(&normalize(phrase))
}

fn fields(doc_type: DocType, confidence: f64, evidence: Option<String>) -> DocumentFields {
    DocumentFields {
        doc_type,
        confidence,
        person_name: None,
        issue_date: None,
        expiry_date: None,
        period_start: None,
        period_end: None,
        issuer: None,
        evidence,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Short synthetic texts in the wording of the fixture generator
    /// (`fixtures/generator/catalogue.ts`). All names and numbers are made up.
    fn sample_texts() -> Vec<(DocType, &'static str)> {
        vec![
            (
                DocType::Passport,
                "PASSPORT Type P Passport No. 999000111 Surname FIXTURE Given names JORDAN \
                 Nationality Exampleland Date of expiry 31 May 2032",
            ),
            (
                DocType::DrivingLicence,
                "DRIVING LICENCE 1. Surname FIXTURE 4b. Valid until 9 February 2033 \
                 5. Licence number FIXTU901010J99AB 9. Categories AM, B, BE",
            ),
            (
                DocType::Evisa,
                "Your immigration status (eVisa) Immigration status Skilled Worker \
                 Permission to stay until 31 August 2029 Right to work Yes \
                 Right to rent Yes Share code (for checks) W12 345 678",
            ),
            (
                DocType::Brp,
                "BIOMETRIC RESIDENCE PERMIT Card number ZX0000001 Type of permit \
                 RESIDENCE PERMIT Place of issue UK Valid until 31 August 2029",
            ),
            (
                DocType::RightToRent,
                "Prove your right to rent in England: check result. Jordan Fixture has a \
                 time-limited right to rent in England. Share code W12 345 678. Checked by \
                 A. Landlord (landlord). The landlord must carry out a follow-up check.",
            ),
            (
                DocType::P60,
                "P60 End of Year Certificate Tax year to 5 April 2026 Employer PAYE \
                 reference 999/ZZ00001 Final tax code 1257L Total for year £42,000.00 \
                 Employee's National Insurance contributions",
            ),
            (
                DocType::P45,
                "P45 Details of employee leaving work Part 1A: copy for employee \
                 1. Employer PAYE reference 999/ZZ00002 4. Leaving date 31 December 2024 \
                 6. Tax code at leaving date 1257L Hand parts 2 and 3 to your new employer.",
            ),
            (
                DocType::Payslip,
                "Payslip Pay period: October 2026 Pay date: 28 October 2026 NI number \
                 QQ123456C Tax code 1257L Basic salary £3,500.00 National Insurance -£210.00 \
                 Net pay £2,555.00",
            ),
            (
                DocType::BankStatement,
                "Northgate Example Bank Current account statement Statement period \
                 1 October 2026 to 31 October 2026 Sort code 99-00-01 Account number 00012345 \
                 Opening balance £1,000.00 Closing balance £1,800.00 Paid out Paid in \
                 Direct debit Lumen Energy Test Co Direct debit Exampleford Council Tax",
            ),
            (
                DocType::UtilityBill,
                "Lumen Energy Test Co Your energy bill Billing period 15 October 2026 to \
                 14 November 2026 Supply address 1 Example Road Electricity used 212 kWh \
                 Gas used 640 kWh Standing charges £18.60",
            ),
            (
                DocType::CouncilTaxBill,
                "Council Tax bill 2026/27 Exampleford Borough Council Valuation band C \
                 Annual charge £1,704.00 Instalments 10 monthly payments",
            ),
            (
                DocType::TenancyAgreement,
                "Assured Shorthold Tenancy Agreement Landlord A. Landlord Tenant Jordan \
                 Fixture Rent £1,200.00 per calendar month Deposit held in a deposit \
                 protection scheme. Either party may end the tenancy with notice.",
            ),
            (
                DocType::EmploymentLetter,
                "To whom it may concern, Confirmation of employment: Jordan Fixture. We \
                 confirm that Jordan Fixture has been employed by Brightwater Widgets Ltd. \
                 The role is permanent and full time, with a basic annual salary of £42,000.",
            ),
        ]
    }

    #[test]
    fn every_type_is_recognised_from_text_alone() {
        for (expected, text) in sample_texts() {
            let got = classify_heuristic("", text);
            assert_eq!(got.doc_type, expected, "text: {text}");
            assert!(got.confidence > 0.5, "{expected:?}: {}", got.confidence);
        }
    }

    #[test]
    fn every_type_is_recognised_from_filename_alone() {
        let cases = [
            ("passport.pdf", DocType::Passport),
            ("Driving_Licence_front.jpg", DocType::DrivingLicence),
            ("evisa-status.pdf", DocType::Evisa),
            ("e-Visa.png", DocType::Evisa),
            ("BRP.heic", DocType::Brp),
            ("right-to-rent-check.pdf", DocType::RightToRent),
            ("P60 2025-26.pdf", DocType::P60),
            ("p45-old-employer.pdf", DocType::P45),
            ("payslip-2026-10.pdf", DocType::Payslip),
            ("bank-statement-2026-11.pdf", DocType::BankStatement),
            ("utility-bill-2026-11.pdf", DocType::UtilityBill),
            ("council-tax-2026-27.pdf", DocType::CouncilTaxBill),
            ("tenancy-agreement.pdf", DocType::TenancyAgreement),
            ("employment-letter.pdf", DocType::EmploymentLetter),
        ];
        for (name, expected) in cases {
            let got = classify_heuristic(name, "");
            assert_eq!(got.doc_type, expected, "file: {name}");
            assert!(
                got.confidence >= 0.5,
                "a title in the filename scores 0.5 or more"
            );
        }
    }

    #[test]
    fn plurals_and_common_filename_variants_are_recognised() {
        // Real folders, not the corpus: whole-word matching needs these spelled out.
        let cases = [
            ("payslips-oct.pdf", DocType::Payslip),
            ("bank statements 2026.pdf", DocType::BankStatement),
            ("statement.pdf", DocType::BankStatement),
            ("drivers-license.jpg", DocType::DrivingLicence),
            ("drivers licence.jpg", DocType::DrivingLicence),
            ("driver licence.jpg", DocType::DrivingLicence),
            ("lease.pdf", DocType::TenancyAgreement),
            ("2025P60.pdf", DocType::P60),
        ];
        for (name, expected) in cases {
            assert_eq!(
                classify_heuristic(name, "").doc_type,
                expected,
                "file: {name}"
            );
        }
        // "statement" alone is only a clue, so the answer is weak.
        assert_eq!(classify_heuristic("statement.pdf", "").confidence, 0.25);
    }

    #[test]
    fn evisa_mentioning_a_brp_stays_evisa() {
        // Reviewer case: three BRP titles used to add up to 9 points and win.
        let got = classify_heuristic(
            "",
            "View your immigration status. If you had a biometric residence permit (BRP) \
             it has been replaced by your eVisa. Share code",
        );
        assert_eq!(got.doc_type, DocType::Evisa);
    }

    #[test]
    fn evisa_mentioning_a_passport_stays_evisa() {
        // Reviewer case: the linked passport's number and nationality used to win.
        let got = classify_heuristic(
            "",
            "Your eVisa. Passport linked to your account: passport number 123. \
             Nationality: Exampleland",
        );
        assert_eq!(got.doc_type, DocType::Evisa);
    }

    #[test]
    fn statement_with_bill_direct_debits_stays_a_bank_statement() {
        // Reviewer case: no "bank statement" heading, and the direct debit lines name
        // other document types further down.
        let got = classify_heuristic(
            "",
            "Your statement\nStatement period 1 October 2026 to 31 October 2026\n\
             Sort code 99-00-01\nAccount number 00012345\nOpening balance £1,000.00\n\
             Direct debit Exampleford Council Tax £142.00\n\
             Direct debit Lumen Energy bill £88.40\nClosing balance £769.60",
        );
        assert_eq!(got.doc_type, DocType::BankStatement);
    }

    #[test]
    fn nested_titles_count_once() {
        // "biometric residence permit" contains "residence permit": one title hit, plus
        // the heading bonus, and nothing else.
        let got = classify_heuristic("", "Biometric residence permit");
        assert_eq!(got.doc_type, DocType::Brp);
        assert_eq!(got.confidence, confidence(TITLE_WEIGHT + HEADING_BONUS));
    }

    #[test]
    fn heading_beats_a_passing_mention() {
        // The P45 is named only in passing, past the heading window.
        let got = classify_heuristic(
            "",
            "P60 End of Year Certificate. Tax year to 5 April 2026. Keep this \
             certificate safe. If you leave this job your employer will give you a P45.",
        );
        assert_eq!(got.doc_type, DocType::P60);
        assert!(
            got.evidence
                .unwrap()
                .starts_with("heuristic: 'p60' in heading")
        );
    }

    #[test]
    fn a_title_far_from_the_start_gets_no_heading_bonus() {
        let filler = "lorem ipsum ".repeat(10);
        let got = classify_heuristic("", &format!("{filler} council tax"));
        assert_eq!(got.doc_type, DocType::CouncilTaxBill);
        assert_eq!(got.confidence, confidence(TITLE_WEIGHT));
    }

    #[test]
    fn every_corpus_filename_gets_its_manifest_type() {
        // The synthetic corpus is the eval input, so the baseline should at least get its
        // own file names right, except names that carry no type at all. Reads only the
        // manifest, not the PDFs.
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/corpus/v1/manifest.json"
        );
        let manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let files = manifest["files"].as_array().unwrap();
        assert!(!files.is_empty());
        for entry in files {
            let file = entry["file"].as_str().unwrap();
            let expected = DocType::from_name(entry["docType"].as_str().unwrap()).unwrap();
            // Pass the file name only, as callers must (see `classify_heuristic`).
            let name = file.rsplit('/').next().unwrap();
            // Camera, scanner and chat-app names carry no clue about the type, so from
            // the name alone the honest answer is Other. Their text decides at runtime.
            let expected = if has_uninformative_name(name) {
                DocType::Other
            } else {
                expected
            };
            assert_eq!(
                classify_heuristic(name, "").doc_type,
                expected,
                "file: {file}"
            );
        }
    }

    /// Names a device or app gives a file ("IMG_0412.HEIC", "Scan 14.pdf",
    /// "WhatsApp Image 2026-12-01.jpg"), as opposed to names a person chose.
    fn has_uninformative_name(name: &str) -> bool {
        let lower = name.to_lowercase();
        ["img_", "img ", "scan", "whatsapp image"]
            .iter()
            .any(|prefix| lower.starts_with(prefix))
    }

    #[test]
    fn camera_and_scanner_names_are_other() {
        for name in [
            "IMG_0412.HEIC",
            "Scan 14.pdf",
            "scan-2026-12-02.pdf",
            "WhatsApp Image 2026-12-01.jpg",
        ] {
            assert!(has_uninformative_name(name), "{name}");
            assert_eq!(
                classify_heuristic(name, "").doc_type,
                DocType::Other,
                "{name}"
            );
        }
    }

    #[test]
    fn unrelated_files_are_other_with_zero_confidence() {
        for (name, text) in [
            ("IMG_2041.jpg", ""),
            (
                "receipt-coffee.pdf",
                "Thank you for your purchase. Flat white £3.20",
            ),
            ("meme.png", "when the build is green on the first try"),
            ("", ""),
        ] {
            let got = classify_heuristic(name, text);
            assert_eq!(got.doc_type, DocType::Other, "file: {name}");
            assert_eq!(got.confidence, 0.0);
            assert_eq!(got.evidence, None);
        }
    }

    #[test]
    fn phrases_match_whole_words_only() {
        // "p45" inside "ap450", "lease" inside "please", "gas" inside "vegas".
        let got = classify_heuristic("ap450-scan.pdf", "please see the vegas photos");
        assert_eq!(got.doc_type, DocType::Other);
    }

    #[test]
    fn evisa_mentioning_right_to_rent_stays_evisa() {
        // The eVisa page lists "Right to rent: Yes", the classic confusable.
        let got = classify_heuristic(
            "status.pdf",
            "View your eVisa. Immigration status: Settled. Right to rent: Yes. Share code ABC",
        );
        assert_eq!(got.doc_type, DocType::Evisa);
    }

    #[test]
    fn p45_and_p60_are_told_apart() {
        let p60 = classify_heuristic("", "P60 End of Year Certificate. Tax year to 5 April 2026");
        let p45 = classify_heuristic("", "P45 Details of employee leaving work. Leaving date");
        assert_eq!(p60.doc_type, DocType::P60);
        assert_eq!(p45.doc_type, DocType::P45);
    }

    #[test]
    fn filename_and_text_add_up() {
        let text_only = classify_heuristic("scan.pdf", "P60 End of Year Certificate");
        let both = classify_heuristic("p60.pdf", "P60 End of Year Certificate");
        assert_eq!(both.doc_type, DocType::P60);
        assert!(both.confidence > text_only.confidence);
    }

    #[test]
    fn text_outweighs_a_misleading_filename() {
        // Users mislabel files; three title hits in the text beat one in the name.
        let got = classify_heuristic(
            "payslip.pdf",
            "Assured Shorthold Tenancy Agreement between landlord and tenant",
        );
        assert_eq!(got.doc_type, DocType::TenancyAgreement);
    }

    #[test]
    fn confidence_grows_with_evidence_but_stays_capped() {
        assert_eq!(confidence(0), 0.0);
        assert_eq!(confidence(3), 0.5);
        assert!(confidence(9) > confidence(3));
        assert_eq!(confidence(1000), MAX_CONFIDENCE);
    }

    #[test]
    fn only_type_confidence_and_evidence_are_filled() {
        let got = classify_heuristic(
            "passport.pdf",
            "PASSPORT Surname FIXTURE Given names JORDAN",
        );
        assert_eq!(got.person_name, None);
        assert_eq!(got.issue_date, None);
        assert_eq!(got.expiry_date, None);
        assert_eq!(got.period_start, None);
        assert_eq!(got.period_end, None);
        assert_eq!(got.issuer, None);
    }

    #[test]
    fn evidence_names_keywords_but_no_document_text() {
        let got = classify_heuristic(
            "passport.pdf",
            "PASSPORT Surname FIXTURE Given names JORDAN",
        );
        let evidence = got.evidence.unwrap();
        assert!(evidence.contains("'passport' in text"), "{evidence}");
        assert!(evidence.contains("'passport' in filename"), "{evidence}");
        assert!(!evidence.to_lowercase().contains("jordan"), "{evidence}");
    }

    #[test]
    fn normalize_lowercases_and_collapses_separators() {
        assert_eq!(
            normalize("Right-to-Rent_check.PDF"),
            " right to rent check pdf "
        );
        assert_eq!(normalize("  "), " ");
        // A digit then a letter is split; a letter then a digit is not.
        assert_eq!(normalize("2025P60.pdf"), " 2025 p60 pdf ");
        assert_eq!(normalize("212kWh"), " 212 kwh ");
        assert_eq!(normalize(""), " ");
    }
}
