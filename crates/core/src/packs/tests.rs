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
    let yaml = pack_with("    doc_types: [employment_letter]\n    count: 1\n    optional: true\n");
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
        by_file: false,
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
