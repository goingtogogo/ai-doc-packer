//! The `extractions` table: page text cached per file hash and extraction version.
use super::DbError;
use super::IndexDb;
use super::from_unix_nanos;
use super::size_from_db;
use super::unix_seconds;
use crate::extract::Page;
use crate::index::IndexedFile;
use rusqlite::{OptionalExtension, params};
use std::path::Path;
use std::path::PathBuf;
use std::time::SystemTime;

impl IndexDb {
    /// The `files` row for `path`, stale or not, or `None` if the path is not indexed.
    /// Extraction reads only files found here (spec §11: only folders the user added).
    pub fn indexed_file(&self, path: &Path) -> Result<Option<IndexedFile>, DbError> {
        // A path that is not UTF-8 is never stored (see `reindex`), so it is not indexed.
        let Some(path_text) = path.to_str() else {
            return Ok(None);
        };
        let file = self
            .conn
            .query_row(
                "SELECT path, size, mtime_ns, hash FROM files WHERE path = ?1",
                params![path_text],
                |row| {
                    Ok(IndexedFile {
                        path: PathBuf::from(row.get::<_, String>(0)?),
                        size: size_from_db(row.get(1)?),
                        mtime: from_unix_nanos(row.get(2)?),
                        hash: row.get(3)?,
                    })
                },
            )
            .optional()?;
        Ok(file)
    }

    /// The cached pages for a file `hash` made by extractor `version`, in page order, or
    /// `None` if there are none (spec §7.2: cache by hash).
    pub fn extraction(&self, hash: &str, version: &str) -> Result<Option<Vec<Page>>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT page, source, text, prompt_version FROM extractions
             WHERE hash = ?1 AND version = ?2 ORDER BY page",
        )?;
        let mut rows = stmt.query(params![hash, version])?;
        let mut pages = Vec::new();
        while let Some(row) = rows.next()? {
            let page: u32 = row.get(0)?;
            let source: String = row.get(1)?;
            let text: Option<String> = row.get(2)?;
            let prompt_version: Option<String> = row.get(3)?;
            // A text column that is NULL where text is expected means a broken row; read
            // it as empty text rather than fail the whole file.
            let page_value = match source.as_str() {
                "text_layer" => Page::Text(text.unwrap_or_default()),
                "vision" => Page::Transcribed {
                    text: text.unwrap_or_default(),
                    prompt_version: prompt_version.unwrap_or_default(),
                },
                "no_text_layer" => Page::NoTextLayer,
                _ => return Err(DbError::UnknownExtractionSource { page }),
            };
            pages.push(page_value);
        }
        if pages.is_empty() {
            Ok(None)
        } else {
            Ok(Some(pages))
        }
    }

    /// Replaces every earlier row for `hash`, whatever its version: only the newest is read.
    /// One transaction, so the cache never holds half a file.
    pub fn store_extraction(
        &mut self,
        hash: &str,
        version: &str,
        pages: &[Page],
    ) -> Result<(), DbError> {
        let created_at = unix_seconds(SystemTime::now());
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM extractions WHERE hash = ?1", params![hash])?;
        for (index, page) in pages.iter().enumerate() {
            let (source, text, prompt_version) = match page {
                Page::Text(text) => ("text_layer", Some(text.as_str()), None),
                Page::Transcribed {
                    text,
                    prompt_version,
                } => ("vision", Some(text.as_str()), Some(prompt_version.as_str())),
                Page::NoTextLayer => ("no_text_layer", None, None),
            };
            tx.execute(
                "INSERT INTO extractions
                    (hash, version, page, source, text, prompt_version, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    hash,
                    version,
                    index as i64 + 1,
                    source,
                    text,
                    prompt_version,
                    created_at
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}
