//! The `traces` table (spec §9).
use super::DbError;
use super::IndexDb;
use super::millis_from_db;
use super::millis_to_db;
use crate::provider::ErrorKind;
use crate::telemetry::Step;
use crate::telemetry::TraceRecord;
use crate::telemetry::is_uuid;
use rusqlite::params;

/// The stored traces, for the debug panel (spec §9).
#[derive(Debug, Clone, PartialEq)]
pub struct StoredTraces {
    /// Oldest first.
    pub traces: Vec<TraceRecord>,
    /// Rows left out because they hold a `step` or `error_kind` this version does not know
    /// (written by a newer app). Counted, so the panel can say some are hidden.
    pub skipped: usize,
}

impl IndexDb {
    /// `status` comes from `error_kind` here, so they never disagree. Ids must be UUIDs made
    /// by core, which keeps a stray path or name out of a row that may be uploaded.
    pub fn insert_trace(&self, trace: &TraceRecord) -> Result<(), DbError> {
        check_trace_id("call_id", Some(trace.call_id()))?;
        check_trace_id("request_id", Some(trace.request_id()))?;
        check_trace_id("parent_id", trace.parent_id())?;
        self.conn.execute(
            "INSERT INTO traces (
                call_id, request_id, parent_id, step, provider, model, prompt_version,
                input_tokens, output_tokens, cost_usd, usage_estimated, latency_ms, ttft_ms,
                status, error_kind, http_status, fallback_level, app_version, os, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                      ?17, ?18, ?19, ?20)",
            params![
                trace.call_id,
                trace.request_id,
                trace.parent_id,
                trace.step.as_str(),
                trace.provider,
                trace.model,
                trace.prompt_version,
                trace.input_tokens,
                trace.output_tokens,
                trace.cost_usd,
                trace.usage_estimated,
                millis_to_db(trace.latency_ms),
                trace.ttft_ms.map(millis_to_db),
                trace.status(),
                trace.error_kind.as_str(),
                trace.http_status,
                trace.fallback_level,
                trace.app_version,
                trace.os,
                trace.created_at,
            ],
        )?;
        Ok(())
    }

    /// Every stored trace this version can read, oldest first.
    pub fn traces(&self) -> Result<StoredTraces, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT call_id, request_id, parent_id, step, provider, model, prompt_version,
                    input_tokens, output_tokens, cost_usd, usage_estimated, latency_ms,
                    ttft_ms, error_kind, http_status, fallback_level, app_version, os,
                    created_at
             FROM traces ORDER BY id",
        )?;
        let mut rows = stmt.query([])?;
        let mut stored = StoredTraces {
            traces: Vec::new(),
            skipped: 0,
        };
        while let Some(row) = rows.next()? {
            let step_text: String = row.get(3)?;
            let kind_text: String = row.get(13)?;
            // A newer app may add kinds; one such row must not hide all the others.
            let (Some(step), Some(error_kind)) = (
                Step::from_name(&step_text),
                ErrorKind::from_name(&kind_text),
            ) else {
                stored.skipped += 1;
                continue;
            };
            let latency_ms: i64 = row.get(11)?;
            let ttft_ms: Option<i64> = row.get(12)?;
            stored.traces.push(TraceRecord {
                call_id: row.get(0)?,
                request_id: row.get(1)?,
                parent_id: row.get(2)?,
                step,
                provider: row.get(4)?,
                model: row.get(5)?,
                prompt_version: row.get(6)?,
                input_tokens: row.get(7)?,
                output_tokens: row.get(8)?,
                cost_usd: row.get(9)?,
                usage_estimated: row.get(10)?,
                latency_ms: millis_from_db(latency_ms),
                ttft_ms: ttft_ms.map(millis_from_db),
                error_kind,
                http_status: row.get(14)?,
                fallback_level: row.get(15)?,
                app_version: row.get(16)?,
                os: row.get(17)?,
                created_at: row.get(18)?,
            });
        }
        Ok(stored)
    }
}

/// Refuses a trace id that is not a UUID. `None` is fine (a record with no parent).
fn check_trace_id(field: &'static str, id: Option<&str>) -> Result<(), DbError> {
    match id {
        Some(id) if !is_uuid(id) => Err(DbError::InvalidTraceId { field }),
        _ => Ok(()),
    }
}
