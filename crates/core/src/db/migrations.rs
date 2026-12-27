//! The schema, one migration per version.
use super::DbError;
use rusqlite::Connection;
use rusqlite_migration::M;
use rusqlite_migration::Migrations;

/// Schema changes, applied in order. The database's `user_version` counts how many have
/// run, so opening an older database brings it up to date. Only ever append to this list.
pub(super) const MIGRATIONS: [&str; 11] = [
    // 1. mtime_ns: nanoseconds since the Unix epoch, so an unchanged file compares equal
    // exactly. indexed_at: seconds since the Unix epoch.
    "CREATE TABLE files (
        path       TEXT PRIMARY KEY NOT NULL,
        size       INTEGER NOT NULL,
        mtime_ns   INTEGER NOT NULL,
        hash       TEXT NOT NULL,
        indexed_at INTEGER NOT NULL
    );
    CREATE INDEX files_by_hash ON files (hash);",
    // 2. last_seen and reindex_runs mark which re-index last found each file. Old rows count
    // as seen, so none is stale before the first run.
    "ALTER TABLE files ADD COLUMN last_seen INTEGER NOT NULL DEFAULT 0;
    UPDATE files SET last_seen = indexed_at * 1000000000;
    CREATE TABLE reindex_runs (
        id      INTEGER PRIMARY KEY CHECK (id = 1),
        seen_at INTEGER NOT NULL
    );",
    // 3. One row per model call (spec §9), metadata only. No CHECK on step or error_kind:
    // SQLite can't change one without a rebuild, so the Rust enums decide.
    "CREATE TABLE traces (
        id              INTEGER PRIMARY KEY,
        call_id         TEXT NOT NULL UNIQUE,
        request_id      TEXT NOT NULL,
        parent_id       TEXT,
        step            TEXT NOT NULL,
        provider        TEXT NOT NULL,
        model           TEXT NOT NULL,
        prompt_version  TEXT,
        input_tokens    INTEGER,
        output_tokens   INTEGER,
        cost_usd        REAL,
        usage_estimated INTEGER NOT NULL CHECK (usage_estimated IN (0, 1)),
        latency_ms      INTEGER NOT NULL,
        ttft_ms         INTEGER,
        status          TEXT NOT NULL,
        error_kind      TEXT NOT NULL,
        http_status     INTEGER,
        fallback_level  INTEGER NOT NULL CHECK (fallback_level BETWEEN 0 AND 3),
        app_version     TEXT NOT NULL,
        os              TEXT NOT NULL,
        created_at      INTEGER NOT NULL
    );
    CREATE INDEX traces_by_request ON traces (request_id);",
    // 4. Page text cached by file hash (spec §7.2), so copies share it. Holds document text:
    // it stays local and never goes into a trace.
    "CREATE TABLE extractions (
        hash           TEXT NOT NULL,
        version        TEXT NOT NULL,
        page           INTEGER NOT NULL CHECK (page >= 1),
        source         TEXT NOT NULL,
        text           TEXT,
        prompt_version TEXT,
        created_at     INTEGER NOT NULL,
        PRIMARY KEY (hash, version, page)
    );",
    // 5. One classification per file hash (spec §7.3). Holds names and dates, so like
    // `extractions` it stays local and never goes into a trace.
    "CREATE TABLE classifications (
        hash           TEXT PRIMARY KEY NOT NULL,
        doc_type       TEXT NOT NULL,
        confidence     REAL NOT NULL CHECK (confidence BETWEEN 0 AND 1),
        person_name    TEXT,
        issue_date     TEXT,
        expiry_date    TEXT,
        period_start   TEXT,
        period_end     TEXT,
        issuer         TEXT,
        evidence       TEXT,
        fallback_level INTEGER NOT NULL CHECK (fallback_level BETWEEN 0 AND 3),
        model          TEXT NOT NULL,
        prompt_version TEXT,
        created_at     INTEGER NOT NULL
    );",
    // 6. The operations log (spec §7.7, ADR 0004). dev and ino let undo tell our file from one
    // with the same bytes written there later; stored as u64 bits, since SQLite is signed.
    "CREATE TABLE operations (
        id         INTEGER PRIMARY KEY,
        kind       TEXT NOT NULL,
        target_dir TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE TABLE operation_files (
        operation_id INTEGER NOT NULL REFERENCES operations (id),
        path         TEXT NOT NULL,
        source_path  TEXT,
        hash         TEXT NOT NULL,
        dev          INTEGER NOT NULL,
        ino          INTEGER NOT NULL,
        state        TEXT NOT NULL,
        PRIMARY KEY (operation_id, path)
    );
    CREATE INDEX operation_files_by_path ON operation_files (path);",
    // 7. Saved plans (spec §7.5). hashes, never paths; rationale and warnings are model output
    // and may hold names or dates, so they stay local, out of traces and eval output.
    "CREATE TABLE plans (
        id         INTEGER PRIMARY KEY,
        pack_id    TEXT NOT NULL,
        as_of      TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE TABLE plan_items (
        plan_id        INTEGER NOT NULL REFERENCES plans (id),
        position       INTEGER NOT NULL CHECK (position >= 1),
        requirement_id TEXT NOT NULL,
        status         TEXT NOT NULL,
        hashes         TEXT NOT NULL,
        rationale      TEXT,
        warnings       TEXT NOT NULL,
        PRIMARY KEY (plan_id, position)
    );",
    // 8. The user's own moves, renames and copies in the file list (ADR 0009). Each is an
    // `operations` row (kind move, rename or copy); one row here per file it touched.
    "CREATE TABLE file_actions (
        operation_id INTEGER NOT NULL REFERENCES operations (id),
        from_path    TEXT NOT NULL,
        to_path      TEXT NOT NULL,
        hash         TEXT NOT NULL,
        dev          INTEGER NOT NULL,
        ino          INTEGER NOT NULL,
        state        TEXT NOT NULL,
        PRIMARY KEY (operation_id, to_path)
    );
    CREATE INDEX file_actions_by_from ON file_actions (from_path);",
    // 9. A type the user set by hand in the file list (#156). Its own table, so storing a new
    // model answer in `classifications` (INSERT OR REPLACE) can never drop it.
    "CREATE TABLE user_types (
        hash     TEXT PRIMARY KEY NOT NULL,
        doc_type TEXT NOT NULL,
        set_at   INTEGER NOT NULL
    );",
    // 10. Exports as one PDF (#113), logged before the PDF is written. pdf_hash keeps it out of
    // the index; the originals let undo and the clean-up keep what may be a last copy.
    "CREATE TABLE exports (
        operation_id INTEGER PRIMARY KEY REFERENCES operations (id),
        pdf_hash     TEXT NOT NULL
    );
    CREATE TABLE export_originals (
        operation_id INTEGER NOT NULL REFERENCES operations (id),
        path         TEXT NOT NULL,
        hash         TEXT NOT NULL,
        PRIMARY KEY (operation_id, path)
    );",
    // 11. What index runs saw at the path of an exported PDF (#113): its size and time, or that
    // it is gone. The hashes are those of the PDF after the user signed it.
    "ALTER TABLE exports ADD COLUMN size INTEGER;
    ALTER TABLE exports ADD COLUMN mtime_ns INTEGER;
    ALTER TABLE exports ADD COLUMN gone INTEGER NOT NULL DEFAULT 0;
    CREATE TABLE export_hashes (hash TEXT PRIMARY KEY NOT NULL);",
];

/// Run every migration the database has not seen yet, in one transaction.
pub(super) fn migrate(conn: &mut Connection) -> Result<(), DbError> {
    let found: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let supported = MIGRATIONS.len() as i64;
    if found > supported {
        return Err(DbError::NewerSchema { found, supported });
    }
    let migrations = Migrations::new(MIGRATIONS.iter().map(|sql| M::up(sql)).collect());
    migrations.to_latest(conn)?;
    Ok(())
}
