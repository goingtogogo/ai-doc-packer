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
    // The baseline should get the eval corpus's own file names right, except names that carry
    // no type. Reads only the manifest.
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

#[test]
fn a_shop_receipt_is_a_receipt() {
    let got = classify_heuristic(
        "receipt-coffee.pdf",
        "Thank you for your purchase. Flat white £3.20",
    );
    assert_eq!(got.doc_type, DocType::Receipt);
    let got = classify_heuristic("IMG_2041.jpg", "Sample Grocers\nReceipt\nTotal £4.10");
    assert_eq!(got.doc_type, DocType::Receipt);
}
