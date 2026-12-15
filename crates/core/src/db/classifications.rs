//! The `classifications` table: one model answer per file hash. Next to it, `user_types`:
//! the type a user set by hand, which every read puts over the model's.
use super::DbError;
use super::IndexDb;
use super::date_from_db;
use super::unix_seconds;
use crate::classify::Classification;
use crate::types::DocType;
use crate::types::DocumentFields;
use chrono::NaiveDate;
use rusqlite::{OptionalExtension, params};
use std::time::SystemTime;

impl IndexDb {
    /// Store the classification of the file with `hash`, replacing any earlier one.
    pub fn store_classification(
        &self,
        hash: &str,
        classification: &Classification,
    ) -> Result<(), DbError> {
        let fields = &classification.fields;
        // NaiveDate writes and reads ISO `YYYY-MM-DD`.
        let date = |d: Option<NaiveDate>| d.map(|d| d.to_string());
        self.conn.execute(
            "INSERT OR REPLACE INTO classifications (
                hash, doc_type, confidence, person_name, issue_date, expiry_date,
                period_start, period_end, issuer, evidence, fallback_level, model,
                prompt_version, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                hash,
                fields.doc_type.as_str(),
                fields.confidence,
                fields.person_name,
                date(fields.issue_date),
                date(fields.expiry_date),
                date(fields.period_start),
                date(fields.period_end),
                fields.issuer,
                fields.evidence,
                classification.fallback_level,
                classification.model,
                classification.prompt_version,
                unix_seconds(SystemTime::now()),
            ],
        )?;
        Ok(())
    }

    /// Saves the type the user picked for the file with `hash`, replacing an earlier pick.
    /// The model's answer stays stored; reads put this type over it.
    pub fn set_user_type(&self, hash: &str, doc_type: DocType) -> Result<(), DbError> {
        self.conn.execute(
            "INSERT OR REPLACE INTO user_types (hash, doc_type, set_at) VALUES (?1, ?2, ?3)",
            params![hash, doc_type.as_str(), unix_seconds(SystemTime::now())],
        )?;
        Ok(())
    }

    /// The type the user set by hand for `hash`, if any.
    pub fn user_type(&self, hash: &str) -> Result<Option<DocType>, DbError> {
        let name: Option<String> = self
            .conn
            .query_row(
                "SELECT doc_type FROM user_types WHERE hash = ?1",
                params![hash],
                |row| row.get(0),
            )
            .optional()?;
        match name {
            None => Ok(None),
            Some(name) => DocType::from_name(&name)
                .map(Some)
                .ok_or(DbError::BadClassification {
                    column: "user_types.doc_type",
                }),
        }
    }

    /// `classification` with the user's hand-set type for `hash` put over it, if there is
    /// one. The user's answer counts as certain, so its confidence is 1.
    pub(crate) fn with_user_type(
        &self,
        hash: &str,
        mut classification: Classification,
    ) -> Result<Classification, DbError> {
        if let Some(doc_type) = self.user_type(hash)? {
            classification.fields.doc_type = doc_type;
            classification.fields.confidence = 1.0;
            classification.by_hand = true;
        }
        Ok(classification)
    }

    /// The stored classification of the file with `hash`, with a hand-set type over the
    /// model's, or `None` if the file has no model answer yet.
    pub fn classification(&self, hash: &str) -> Result<Option<Classification>, DbError> {
        let row = self
            .conn
            .query_row(
                "SELECT doc_type, confidence, person_name, issue_date, expiry_date,
                        period_start, period_end, issuer, evidence, fallback_level, model,
                        prompt_version
                 FROM classifications WHERE hash = ?1",
                params![hash],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, f64>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        [
                            row.get::<_, Option<String>>(3)?,
                            row.get::<_, Option<String>>(4)?,
                            row.get::<_, Option<String>>(5)?,
                            row.get::<_, Option<String>>(6)?,
                        ],
                        row.get::<_, Option<String>>(7)?,
                        row.get::<_, Option<String>>(8)?,
                        row.get::<_, u8>(9)?,
                        row.get::<_, String>(10)?,
                        row.get::<_, Option<String>>(11)?,
                    ))
                },
            )
            .optional()?;
        let Some((doc_type, confidence, person_name, dates, issuer, evidence, level, model, pv)) =
            row
        else {
            return Ok(None);
        };
        let doc_type = DocType::from_name(&doc_type)
            .ok_or(DbError::BadClassification { column: "doc_type" })?;
        let [issue_date, expiry_date, period_start, period_end] = dates;
        let stored = Classification {
            fields: DocumentFields {
                doc_type,
                confidence,
                person_name,
                issue_date: date_from_db("issue_date", issue_date)?,
                expiry_date: date_from_db("expiry_date", expiry_date)?,
                period_start: date_from_db("period_start", period_start)?,
                period_end: date_from_db("period_end", period_end)?,
                issuer,
                evidence,
            },
            fallback_level: level,
            model,
            prompt_version: pv,
            by_hand: false,
        };
        Ok(Some(self.with_user_type(hash, stored)?))
    }
}
