//! Plans, the operations log, classifications, extractions and traces.

use super::*;

fn verified_plan() -> VerifiedPlan {
    VerifiedPlan {
        pack_id: "uk-visa".into(),
        as_of: NaiveDate::from_ymd_opt(2026, 4, 10).unwrap(),
        items: vec![
            VerifiedItem {
                requirement_id: "passport".into(),
                status: ItemStatus::Problem,
                hashes: vec!["h1".into()],
                rationale: Some("Valid passport.".into()),
                warnings: vec![Warning {
                    check: "not_expired".into(),
                    outcome: Outcome::Fail,
                    reason: "expired 2026-03-01, before the as-of date 2026-04-10".into(),
                    file: Some(1),
                }],
            },
            VerifiedItem {
                requirement_id: "payslips".into(),
                status: ItemStatus::Missing,
                hashes: Vec::new(),
                rationale: None,
                warnings: vec![Warning {
                    check: "count".into(),
                    outcome: Outcome::Fail,
                    reason: "0 usable file(s), needs at least 3".into(),
                    file: None,
                }],
            },
            VerifiedItem {
                requirement_id: "p60".into(),
                status: ItemStatus::Ok,
                hashes: vec!["h2".into(), "h3".into()],
                rationale: Some("Latest tax year.".into()),
                warnings: vec![Warning {
                    check: "name_matches_owner".into(),
                    outcome: Outcome::Unknown,
                    reason: "no name found".into(),
                    file: Some(2),
                }],
            },
        ],
    }
}

#[test]
fn a_saved_plan_reads_back_as_it_was_stored() {
    let mut db = IndexDb::open_in_memory().unwrap();
    let plan = verified_plan();

    let first = db.save_plan(&plan).unwrap();
    let second = db.save_plan(&plan).unwrap();

    assert_ne!(first, second);
    assert_eq!(db.saved_plan(first).unwrap(), Some(plan.clone()));
    assert_eq!(db.saved_plan(second).unwrap(), Some(plan));
    assert_eq!(db.saved_plan(second + 1).unwrap(), None);
}

#[test]
fn a_saved_plan_item_with_an_unknown_status_is_an_error_naming_the_column() {
    let mut db = IndexDb::open_in_memory().unwrap();
    let id = db.save_plan(&verified_plan()).unwrap();
    db.conn
        .execute(
            "UPDATE plan_items SET status = 'done' WHERE position = 1",
            [],
        )
        .unwrap();

    let error = db.saved_plan(id).unwrap_err();

    assert!(matches!(error, DbError::BadPlan { column: "status" }));
}

#[test]
fn a_saved_plan_with_unreadable_warnings_is_an_error_naming_the_column() {
    let mut db = IndexDb::open_in_memory().unwrap();
    let id = db.save_plan(&verified_plan()).unwrap();
    db.conn
            .execute(
                "UPDATE plan_items SET warnings = '[{\"check\": \"count\", \"outcome\": \"maybe\", \"reason\": \"\", \"file\": null}]'",
                [],
            )
            .unwrap();

    let error = db.saved_plan(id).unwrap_err();

    assert!(matches!(error, DbError::BadPlan { column: "warnings" }));
}

#[test]
fn the_operations_log_keeps_files_in_order_with_their_state() {
    let db = IndexDb::open_in_memory().unwrap();
    let op = db.start_apply("/out").unwrap();
    db.log_created_file(
        op,
        "/out/01-a.pdf",
        Some("/docs/a.pdf"),
        "h1",
        (1, u64::MAX),
    )
    .unwrap();
    db.log_created_file(op, "/out/README.txt", None, "h2", (1, 2))
        .unwrap();
    db.set_file_state(op, "/out/README.txt", LoggedFileState::Removed)
        .unwrap();

    let files = db.operation_files(op).unwrap().unwrap();

    assert_eq!(files.len(), 2);
    assert_eq!(files[0].path, PathBuf::from("/out/01-a.pdf"));
    assert_eq!(files[0].source, Some(PathBuf::from("/docs/a.pdf")));
    assert_eq!(files[0].state, LoggedFileState::Created);
    // A u64 above i64::MAX survives the signed column.
    assert_eq!(files[0].ino, u64::MAX);
    assert_eq!(files[1].source, None);
    assert_eq!(files[1].state, LoggedFileState::Removed);
}

#[test]
fn a_path_is_owned_by_a_later_apply_only_while_that_apply_keeps_it() {
    let db = IndexDb::open_in_memory().unwrap();
    let first = db.start_apply("/out").unwrap();
    db.log_created_file(first, "/out/01-a.pdf", None, "h", (1, 2))
        .unwrap();
    assert!(
        !db.path_owned_by_later_apply(first, "/out/01-a.pdf")
            .unwrap()
    );

    let second = db.start_apply("/out").unwrap();
    db.log_created_file(second, "/out/01-a.pdf", None, "h", (1, 2))
        .unwrap();
    assert!(
        db.path_owned_by_later_apply(first, "/out/01-a.pdf")
            .unwrap()
    );
    assert!(
        !db.path_owned_by_later_apply(second, "/out/01-a.pdf")
            .unwrap()
    );

    db.set_file_state(second, "/out/01-a.pdf", LoggedFileState::Removed)
        .unwrap();
    assert!(
        !db.path_owned_by_later_apply(first, "/out/01-a.pdf")
            .unwrap()
    );
}

fn sample_classification(level: u8) -> Classification {
    Classification {
        fields: DocumentFields {
            doc_type: DocType::P60,
            confidence: 0.93,
            person_name: Some("Alex Example".into()),
            issue_date: NaiveDate::from_ymd_opt(2025, 5, 20),
            expiry_date: None,
            period_start: NaiveDate::from_ymd_opt(2024, 4, 6),
            period_end: NaiveDate::from_ymd_opt(2025, 4, 5),
            issuer: Some("Example Ltd".into()),
            evidence: Some("Title 'P60 End of Year Certificate'".into()),
        },
        fallback_level: level,
        model: "deepseek-ai/DeepSeek-V4.1-Flash-1017".into(),
        prompt_version: Some("classify-v1".into()),
        by_hand: false,
    }
}

#[test]
fn a_classification_round_trips_and_a_new_one_replaces_it() {
    let db = IndexDb::open_in_memory().unwrap();
    let first = sample_classification(0);
    db.store_classification("h1", &first).unwrap();
    assert_eq!(db.classification("h1").unwrap(), Some(first));
    assert_eq!(db.classification("other").unwrap(), None);

    let mut second = sample_classification(2);
    second.model = "nvidia/Nemotron-3.5-Super-VL".into();
    db.store_classification("h1", &second).unwrap();
    assert_eq!(db.classification("h1").unwrap(), Some(second));
}

#[test]
fn a_type_set_by_hand_is_read_over_the_model_answer_and_outlives_a_new_one() {
    let db = IndexDb::open_in_memory().unwrap();
    db.store_classification("h1", &sample_classification(0))
        .unwrap();
    db.set_user_type("h1", DocType::BankStatement).unwrap();

    let read = db.classification("h1").unwrap().unwrap();
    assert_eq!(read.fields.doc_type, DocType::BankStatement);
    assert!(read.by_hand);
    assert_eq!(read.fields.confidence, 1.0);
    // Only the type is the user's: dates and names stay the model's, for the rules.
    assert_eq!(read.fields.period_end, NaiveDate::from_ymd_opt(2025, 4, 5));
    assert_eq!(read.model, "deepseek-ai/DeepSeek-V4.1-Flash-1017");

    db.store_classification("h1", &sample_classification(1))
        .unwrap();
    let read = db.classification("h1").unwrap().unwrap();
    assert_eq!(read.fields.doc_type, DocType::BankStatement);
    assert_eq!(read.fallback_level, 1);

    db.set_user_type("h1", DocType::P60).unwrap();
    assert_eq!(db.user_type("h1").unwrap(), Some(DocType::P60));
}

#[test]
fn a_type_set_by_hand_alone_is_not_a_classification() {
    let db = IndexDb::open_in_memory().unwrap();
    db.set_user_type("h1", DocType::Passport).unwrap();
    // No model answer yet: the file still needs classifying, for its dates.
    assert_eq!(db.classification("h1").unwrap(), None);
    assert_eq!(db.user_type("h1").unwrap(), Some(DocType::Passport));
}

#[test]
fn an_unknown_hand_set_type_names_the_column_not_the_value() {
    let db = IndexDb::open_in_memory().unwrap();
    db.conn
        .execute(
            "INSERT INTO user_types (hash, doc_type, set_at) VALUES ('h1', 'library_card', 0)",
            [],
        )
        .unwrap();
    let err = db.user_type("h1").unwrap_err();
    assert!(matches!(
        err,
        DbError::BadClassification {
            column: "user_types.doc_type"
        }
    ));
    assert!(!err.to_string().contains("library_card"));
}

#[test]
fn the_classifications_table_refuses_a_fallback_level_over_3() {
    let db = IndexDb::open_in_memory().unwrap();
    assert!(
        db.store_classification("h1", &sample_classification(4))
            .is_err()
    );
}

#[test]
fn an_unreadable_classification_names_the_column_not_the_value() {
    let db = IndexDb::open_in_memory().unwrap();
    db.store_classification("h1", &sample_classification(0))
        .unwrap();
    db.conn
        .execute(
            "UPDATE classifications SET issue_date = 'secret 20 May' WHERE hash = 'h1'",
            [],
        )
        .unwrap();
    let err = db.classification("h1").unwrap_err();
    assert!(matches!(
        err,
        DbError::BadClassification {
            column: "issue_date"
        }
    ));
    assert!(!err.to_string().contains("secret"));

    db.conn
        .execute(
            "UPDATE classifications SET doc_type = 'library_card' WHERE hash = 'h1'",
            [],
        )
        .unwrap();
    assert!(matches!(
        db.classification("h1").unwrap_err(),
        DbError::BadClassification { column: "doc_type" }
    ));
}

#[test]
fn an_extraction_round_trips_in_page_order() {
    let mut db = IndexDb::open_in_memory().unwrap();
    let pages = vec![
        Page::Text("typed letter".into()),
        Page::NoTextLayer,
        Page::Transcribed {
            text: "scanned page".into(),
            prompt_version: "transcribe-v1".into(),
        },
    ];

    db.store_extraction("h1", "v1", &pages).unwrap();

    assert_eq!(db.extraction("h1", "v1").unwrap(), Some(pages));
    assert_eq!(db.extraction("other", "v1").unwrap(), None);
    // Another extractor or prompt version is a cache miss.
    assert_eq!(db.extraction("h1", "v2").unwrap(), None);
}

#[test]
fn storing_an_extraction_again_replaces_every_page() {
    let mut db = IndexDb::open_in_memory().unwrap();
    db.store_extraction("h1", "v1", &[Page::NoTextLayer, Page::NoTextLayer])
        .unwrap();

    // #58 fills in rendered pages by storing the whole file again.
    let filled = vec![Page::Transcribed {
        text: "page one".into(),
        prompt_version: "transcribe-v1".into(),
    }];
    db.store_extraction("h1", "v2", &filled).unwrap();

    assert_eq!(db.extraction("h1", "v2").unwrap(), Some(filled));
    assert_eq!(db.extraction("h1", "v1").unwrap(), None);
}

#[test]
fn indexed_file_finds_only_indexed_paths() {
    let dir = TempDir::new().unwrap();
    let docs = dir.path().join("docs");
    let path = write(&docs, "a.pdf", b"x");
    let mut db = IndexDb::open_in_memory().unwrap();
    db.reindex(&[&docs]).unwrap();

    let found = db.indexed_file(&path).unwrap().unwrap();

    assert_eq!(Some(found.hash), stored_hash(&db, &path));
    assert_eq!(db.indexed_file(&docs.join("b.pdf")).unwrap(), None);
}

#[test]
fn an_unknown_extraction_source_is_an_error_naming_the_page_only() {
    let db = IndexDb::open_in_memory().unwrap();
    db.conn
        .execute(
            "INSERT INTO extractions (hash, version, page, source, text, created_at)
                 VALUES ('h1', 'v1', 2, 'telepathy', 'secret text', 0)",
            [],
        )
        .unwrap();

    let err = db.extraction("h1", "v1").unwrap_err();

    assert!(matches!(err, DbError::UnknownExtractionSource { page: 2 }));
    assert!(!err.to_string().contains("secret"));
}

#[test]
fn the_traces_table_refuses_a_fallback_level_over_3() {
    let db = IndexDb::open_in_memory().unwrap();
    let result = db.conn.execute(
        "INSERT INTO traces (call_id, request_id, step, provider, model, usage_estimated,
                latency_ms, status, error_kind, fallback_level, app_version, os, created_at)
             VALUES ('c', 'r', 'classify', 'mock', 'm', 0, 1, 'ok', 'ok', 4, '0.1.0', 'macos',
                0)",
        [],
    );
    assert!(result.is_err());
}

#[test]
fn trace_rows_with_an_unknown_step_or_error_kind_are_skipped_and_counted() {
    let db = IndexDb::open_in_memory().unwrap();
    for (call_id, step, kind) in [
        ("c1", "classify", "ok"),
        ("c2", "classify", "from_the_future"),
        ("c3", "summarise", "ok"),
    ] {
        db.conn
            .execute(
                "INSERT INTO traces (call_id, request_id, step, provider, model,
                        usage_estimated, latency_ms, status, error_kind, fallback_level,
                        app_version, os, created_at)
                     VALUES (?1, 'r', ?2, 'mock', 'm', 0, 1, 'ok', ?3, 0, '9.0.0', 'macos', 0)",
                params![call_id, step, kind],
            )
            .unwrap();
    }
    let stored = db.traces().unwrap();
    assert_eq!(stored.skipped, 2);
    assert_eq!(stored.traces.len(), 1);
    assert_eq!(stored.traces[0].call_id, "c1");
}

#[test]
fn a_removed_folders_classified_files_are_never_offered_to_a_plan() {
    let dir = TempDir::new().unwrap();
    let kept = dir.path().join("kept");
    let removed = dir.path().join("removed");
    let kept_file = write(&kept, "p60.pdf", b"kept document");
    let old_file = write(&removed, "old.pdf", b"old document");
    let mut db = IndexDb::open_in_memory().unwrap();
    db.reindex(&[&kept, &removed]).unwrap();
    let kept_hash = stored_hash(&db, &kept_file).unwrap();
    let old_hash = stored_hash(&db, &old_file).unwrap();
    db.store_classification(&kept_hash, &sample_classification(0))
        .unwrap();
    db.store_classification(&old_hash, &sample_classification(0))
        .unwrap();

    db.reindex(&[&kept]).unwrap();

    // The classification outlives the folder (it is keyed by hash), but nothing reads it.
    assert!(db.classification(&old_hash).unwrap().is_some());
    let planned: Vec<String> = crate::planner::load_documents(&db)
        .unwrap()
        .into_iter()
        .map(|doc| doc.hash)
        .collect();
    assert_eq!(planned, std::slice::from_ref(&kept_hash));
    let (offered, _) = crate::picker::classified_files(&db).unwrap();
    let picked: Vec<&str> = offered.iter().map(|o| o.candidate.hash.as_str()).collect();
    assert_eq!(picked, [kept_hash.as_str()]);
}
