//! Saved plans (spec §7.5).
use super::DbError;
use super::IndexDb;
use super::unix_seconds;
use crate::rules::Outcome;
use crate::verify::ItemStatus;
use crate::verify::VerifiedItem;
use crate::verify::VerifiedPlan;
use crate::verify::Warning;
use chrono::NaiveDate;
use rusqlite::{OptionalExtension, params};
use std::time::SystemTime;

/// Saved plans (spec §7.5): a verified plan, kept so the Plan card can be shown again
/// and applied later without asking the model again.
impl IndexDb {
    /// Store a verified plan and return its id. One transaction, so a plan is never
    /// stored without some of its items.
    pub fn save_plan(&mut self, plan: &VerifiedPlan) -> Result<i64, DbError> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO plans (pack_id, as_of, created_at) VALUES (?1, ?2, ?3)",
            params![
                plan.pack_id,
                plan.as_of.to_string(),
                unix_seconds(SystemTime::now())
            ],
        )?;
        let plan_id = tx.last_insert_rowid();
        for (i, item) in plan.items.iter().enumerate() {
            let warnings: Vec<_> = item
                .warnings
                .iter()
                .map(|w| {
                    serde_json::json!({
                        "check": w.check,
                        "outcome": w.outcome.name(),
                        "reason": w.reason,
                        "file": w.file,
                    })
                })
                .collect();
            tx.execute(
                "INSERT INTO plan_items (plan_id, position, requirement_id, status, hashes,
                                         rationale, warnings)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    plan_id,
                    (i + 1) as i64,
                    item.requirement_id,
                    item.status.as_str(),
                    serde_json::json!(item.hashes).to_string(),
                    item.rationale,
                    serde_json::Value::Array(warnings).to_string(),
                ],
            )?;
        }
        tx.commit()?;
        Ok(plan_id)
    }

    /// The saved plan with `plan_id`, items in the pack's order, or `None` if there is
    /// no such plan.
    pub fn saved_plan(&self, plan_id: i64) -> Result<Option<VerifiedPlan>, DbError> {
        let header = self
            .conn
            .query_row(
                "SELECT pack_id, as_of FROM plans WHERE id = ?1",
                params![plan_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((pack_id, as_of)) = header else {
            return Ok(None);
        };
        let as_of = as_of
            .parse::<NaiveDate>()
            .map_err(|_| DbError::BadPlan { column: "as_of" })?;

        let mut stmt = self.conn.prepare(
            "SELECT requirement_id, status, hashes, rationale, warnings FROM plan_items
             WHERE plan_id = ?1 ORDER BY position",
        )?;
        let rows = stmt.query_map(params![plan_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?;
        let mut items = Vec::new();
        for row in rows {
            let (requirement_id, status, hashes, rationale, warnings) = row?;
            let status = ItemStatus::parse(&status).ok_or(DbError::BadPlan { column: "status" })?;
            let hashes: Vec<String> =
                serde_json::from_str(&hashes).map_err(|_| DbError::BadPlan { column: "hashes" })?;
            items.push(VerifiedItem {
                requirement_id,
                status,
                hashes,
                rationale,
                warnings: warnings_from_db(&warnings)?,
            });
        }
        Ok(Some(VerifiedPlan {
            pack_id,
            as_of,
            items,
        }))
    }
}

/// A stored warning, as `save_plan` writes it.
#[derive(serde::Deserialize)]
struct StoredWarning {
    check: String,
    outcome: String,
    reason: String,
    file: Option<usize>,
}

/// Reads the `warnings` JSON of a plan item back.
fn warnings_from_db(text: &str) -> Result<Vec<Warning>, DbError> {
    let stored: Vec<StoredWarning> =
        serde_json::from_str(text).map_err(|_| DbError::BadPlan { column: "warnings" })?;
    let mut warnings = Vec::new();
    for w in stored {
        let outcome = Outcome::parse(&w.outcome).ok_or(DbError::BadPlan { column: "warnings" })?;
        warnings.push(Warning {
            check: w.check,
            outcome,
            reason: w.reason,
            file: w.file,
        });
    }
    Ok(warnings)
}
