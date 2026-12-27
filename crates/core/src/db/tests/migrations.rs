//! Opening a database of every older schema version.

use super::*;

#[test]
fn migrating_a_version_1_database_keeps_rows_and_marks_none_stale() {
    let (_db_dir, db_path) = temp_db();
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(MIGRATIONS[0]).unwrap();
    conn.pragma_update(None, "user_version", 1).unwrap();
    conn.execute(
        "INSERT INTO files (path, size, mtime_ns, hash, indexed_at)
             VALUES ('/docs/a.pdf', 1, 0, 'h', 1700000000)",
        [],
    )
    .unwrap();
    drop(conn);

    let db = IndexDb::open(&db_path).unwrap();

    assert_eq!(user_version(&db), MIGRATIONS.len() as i64);
    assert_eq!(
        paths(db.current_files().unwrap()),
        [PathBuf::from("/docs/a.pdf")]
    );
    assert!(db.stale_files().unwrap().is_empty());
    let last_seen: i64 = db
        .conn
        .query_row("SELECT last_seen FROM files", [], |row| row.get(0))
        .unwrap();
    assert_eq!(last_seen, 1_700_000_000_000_000_000);
}

#[test]
fn migrating_a_version_2_database_keeps_files_and_adds_an_empty_traces_table() {
    let (_db_dir, db_path) = temp_db();
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(MIGRATIONS[0]).unwrap();
    conn.execute_batch(MIGRATIONS[1]).unwrap();
    conn.pragma_update(None, "user_version", 2).unwrap();
    conn.execute(
        "INSERT INTO files (path, size, mtime_ns, hash, indexed_at, last_seen)
             VALUES ('/docs/a.pdf', 1, 0, 'h', 1700000000, 1)",
        [],
    )
    .unwrap();
    drop(conn);

    let db = IndexDb::open(&db_path).unwrap();

    assert_eq!(user_version(&db), MIGRATIONS.len() as i64);
    assert_eq!(paths(db.files().unwrap()), [PathBuf::from("/docs/a.pdf")]);
    assert!(db.traces().unwrap().traces.is_empty());
}

#[test]
fn migrating_a_version_3_database_keeps_traces_and_adds_an_empty_extractions_table() {
    let (_db_dir, db_path) = temp_db();
    let conn = Connection::open(&db_path).unwrap();
    for sql in &MIGRATIONS[..3] {
        conn.execute_batch(sql).unwrap();
    }
    conn.pragma_update(None, "user_version", 3).unwrap();
    conn.execute(
        "INSERT INTO files (path, size, mtime_ns, hash, indexed_at, last_seen)
             VALUES ('/docs/a.pdf', 1, 0, 'h', 1700000000, 1)",
        [],
    )
    .unwrap();
    drop(conn);

    let db = IndexDb::open(&db_path).unwrap();

    assert_eq!(user_version(&db), MIGRATIONS.len() as i64);
    assert_eq!(paths(db.files().unwrap()), [PathBuf::from("/docs/a.pdf")]);
    assert_eq!(db.extraction("h", "v1").unwrap(), None);
}

#[test]
fn migrating_a_version_4_database_keeps_extractions_and_adds_classifications() {
    let (_db_dir, db_path) = temp_db();
    let conn = Connection::open(&db_path).unwrap();
    for sql in &MIGRATIONS[..4] {
        conn.execute_batch(sql).unwrap();
    }
    conn.pragma_update(None, "user_version", 4).unwrap();
    conn.execute(
        "INSERT INTO extractions (hash, version, page, source, text, created_at)
             VALUES ('h', 'v', 1, 'text_layer', 'kept', 0)",
        [],
    )
    .unwrap();
    drop(conn);

    let db = IndexDb::open(&db_path).unwrap();

    assert_eq!(user_version(&db), MIGRATIONS.len() as i64);
    assert_eq!(
        db.extraction("h", "v").unwrap(),
        Some(vec![Page::Text("kept".into())])
    );
    assert_eq!(db.classification("h").unwrap(), None);
}

#[test]
fn migrating_a_version_5_database_keeps_classifications_and_adds_the_operations_log() {
    let (_db_dir, db_path) = temp_db();
    let conn = Connection::open(&db_path).unwrap();
    for sql in &MIGRATIONS[..5] {
        conn.execute_batch(sql).unwrap();
    }
    conn.pragma_update(None, "user_version", 5).unwrap();
    conn.execute(
        "INSERT INTO classifications (hash, doc_type, confidence, fallback_level, model,
                                          created_at)
             VALUES ('h', 'p60', 0.5, 3, 'heuristic', 0)",
        [],
    )
    .unwrap();
    drop(conn);

    let db = IndexDb::open(&db_path).unwrap();

    assert_eq!(user_version(&db), MIGRATIONS.len() as i64);
    assert!(db.classification("h").unwrap().is_some());
    assert_eq!(db.operation_files(1).unwrap(), None);
}

#[test]
fn migrating_a_version_6_database_keeps_the_operations_log_and_adds_plans() {
    let (_db_dir, db_path) = temp_db();
    let conn = Connection::open(&db_path).unwrap();
    for sql in &MIGRATIONS[..6] {
        conn.execute_batch(sql).unwrap();
    }
    conn.pragma_update(None, "user_version", 6).unwrap();
    conn.execute(
        "INSERT INTO operations (kind, target_dir, created_at) VALUES ('apply', '/out', 0)",
        [],
    )
    .unwrap();
    drop(conn);

    let db = IndexDb::open(&db_path).unwrap();

    assert_eq!(user_version(&db), MIGRATIONS.len() as i64);
    assert_eq!(db.operation_files(1).unwrap(), Some(Vec::new()));
    assert_eq!(db.saved_plan(1).unwrap(), None);
}

#[test]
fn migrating_a_version_8_database_keeps_classifications_and_adds_user_types() {
    let (_db_dir, db_path) = temp_db();
    let conn = Connection::open(&db_path).unwrap();
    for sql in &MIGRATIONS[..8] {
        conn.execute_batch(sql).unwrap();
    }
    conn.pragma_update(None, "user_version", 8).unwrap();
    conn.execute(
        "INSERT INTO classifications (hash, doc_type, confidence, fallback_level, model,
                created_at) VALUES ('h', 'passport', 0.9, 0, 'm', 0)",
        [],
    )
    .unwrap();
    drop(conn);

    let db = IndexDb::open(&db_path).unwrap();

    assert_eq!(user_version(&db), MIGRATIONS.len() as i64);
    let read = db.classification("h").unwrap().unwrap();
    assert_eq!(read.fields.doc_type, DocType::Passport);
    assert!(!read.by_hand);
    assert_eq!(db.user_type("h").unwrap(), None);
}

#[test]
fn migrating_a_version_9_database_keeps_applies_and_adds_exports() {
    let (_db_dir, db_path) = temp_db();
    let conn = Connection::open(&db_path).unwrap();
    for sql in &MIGRATIONS[..9] {
        conn.execute_batch(sql).unwrap();
    }
    conn.pragma_update(None, "user_version", 9).unwrap();
    conn.execute_batch(
        "INSERT INTO operations VALUES (1, 'apply', '/pack', 0);
         INSERT INTO operation_files VALUES (1, '/pack/README.txt', NULL, 'h', 0, 0, 'created');",
    )
    .unwrap();
    drop(conn);

    let db = IndexDb::open(&db_path).unwrap();

    assert_eq!(user_version(&db), MIGRATIONS.len() as i64);
    assert_eq!(db.operation_files(1).unwrap().unwrap().len(), 1);
    assert!(db.export_originals(1).unwrap().is_empty());
}

#[test]
fn migrating_a_version_10_database_keeps_exports() {
    let (_db_dir, db_path) = temp_db();
    let conn = Connection::open(&db_path).unwrap();
    for sql in &MIGRATIONS[..10] {
        conn.execute_batch(sql).unwrap();
    }
    conn.pragma_update(None, "user_version", 10).unwrap();
    conn.execute_batch(
        "INSERT INTO operations VALUES (1, 'apply', '/pack', 0);
         INSERT INTO exports VALUES (1, 'h');
         INSERT INTO export_originals VALUES (1, '/a.pdf', 'a');",
    )
    .unwrap();
    drop(conn);

    let db = IndexDb::open(&db_path).unwrap();

    assert_eq!(user_version(&db), MIGRATIONS.len() as i64);
    assert_eq!(db.export_originals(1).unwrap().len(), 1);
}
