//! Extract (spec §7.2): a file's text page by page, cached by hash and extractor version.
//! Scanned pages and images go to the vision role; only those pages, not the whole file.

pub mod image;
pub mod pdf;
pub mod render;
pub mod vision;

use std::fs;
use std::io::Read;
use std::path::Path;

use crate::db::{DbError, IndexDb};
use crate::index::{IndexedFile, open_no_follow};
use crate::pricing::Pricing;
use crate::provider::{Provider, ProviderError, RoleConfig};
use crate::telemetry::TraceContext;

pub use image::{ConvertError, ImageConverter, SipsConverter};
pub use pdf::pdf_pages;
pub use render::{CoreGraphicsRenderer, RENDER_DPI, RenderError};
pub use vision::{TRANSCRIBE_PROMPT, TRANSCRIBE_PROMPT_VERSION, transcribe};

/// The version of the local extraction code (PDF text, page splitting). Bump it when a
/// change would give different text for the same file, so old cache rows are not reused.
pub const EXTRACTOR_VERSION: &str = "extract-v1";

/// The cache version: the extractor and the transcription prompt together. A new prompt
/// file (`transcribe-v2`) or a bumped `EXTRACTOR_VERSION` misses the cache.
pub fn extraction_version() -> String {
    format!("{EXTRACTOR_VERSION}+{TRANSCRIBE_PROMPT_VERSION}")
}

/// The text of one page. An image is one page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Page {
    /// From the PDF's own text layer.
    Text(String),
    /// Read from an image by the vision model.
    Transcribed {
        text: String,
        /// The prompt's version id, for example `transcribe-v1`.
        prompt_version: String,
    },
    /// A PDF page with no text layer, usually a scan, that was not rendered because no
    /// `PdfRenderer` was given. Cached, and read again once a renderer is given.
    NoTextLayer,
}

/// The text of every page that has some, in page order, with a blank line between. It is
/// what classify sends, so it is in the cassette keys: changing it breaks replay.
pub fn joined_text(pages: &[Page]) -> String {
    let texts: Vec<&str> = pages
        .iter()
        .filter_map(|page| match page {
            Page::Text(text) => Some(text.as_str()),
            Page::Transcribed { text, .. } => Some(text.as_str()),
            Page::NoTextLayer => None,
        })
        .collect();
    texts.join("\n\n")
}

/// One file's extraction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extraction {
    /// The file's BLAKE3 hash, the cache key.
    pub hash: String,
    /// In page order, page 1 first.
    pub pages: Vec<Page>,
    /// True when the pages came from the `extractions` table and nothing was read or sent.
    pub from_cache: bool,
}

/// The kinds of file extraction supports (spec §7.2: `.pdf .png .jpg .jpeg .heic`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Pdf,
    Png,
    Jpeg,
    Heic,
}

impl FileKind {
    /// The kind for `path`'s extension, ignoring case (iPhone files are `.HEIC`).
    /// `None` for anything else.
    pub fn of(path: &Path) -> Option<FileKind> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "pdf" => Some(FileKind::Pdf),
            "png" => Some(FileKind::Png),
            "jpg" | "jpeg" => Some(FileKind::Jpeg),
            "heic" => Some(FileKind::Heic),
            _ => None,
        }
    }
}

/// Draws one page of a PDF as a PNG, so a scanned page can go to the vision model.
/// `CoreGraphicsRenderer` is the macOS one (spike #39).
pub trait PdfRenderer {
    /// `page` counts from 1. Returns the PNG bytes.
    fn render_page(&self, pdf: &[u8], page: u32) -> Result<Vec<u8>, RenderError>;
}

/// Why a file could not be extracted. Messages never hold a path or text, so they are
/// safe to log; `Provider`'s source may quote the request and is not.
#[derive(Debug, thiserror::Error)]
pub enum ExtractError {
    #[error("file type not supported")]
    Unsupported,
    /// The path is not in the index. Only files under folders the user added are read
    /// (spec §11), and the index is the record of those.
    #[error("the file is not in the index")]
    NotIndexed,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// The file's size or bytes no longer match its index row. Re-index first, or the
    /// cache would store text under a hash it does not belong to.
    #[error("the file changed since it was indexed")]
    ChangedSinceIndex,
    /// Password-protected. We never ask for or store passwords (spike #39 §7.4).
    #[error("the PDF is locked with a password, not read")]
    PdfLocked,
    /// The PDF could not be parsed. No detail is kept: the parser's message may quote
    /// the file.
    #[error("the PDF could not be read")]
    PdfUnreadable,
    #[error(transparent)]
    Render(#[from] RenderError),
    #[error(transparent)]
    Convert(#[from] ConvertError),
    /// The vision call failed; its trace was stored. The provider error is the `source`
    /// because its HTTP text may quote the request.
    #[error("transcription failed")]
    Provider(#[source] ProviderError),
    /// The vision reply stopped at `max_tokens`, so the end of the document is missing.
    #[error("the transcription was cut off at the output limit")]
    TranscriptionCutOff,
    #[error(transparent)]
    Db(#[from] DbError),
}

/// What extraction needs besides the file: the vision model and where to put temporary
/// images.
pub struct Extractor<'a> {
    pub provider: &'a Provider,
    /// The vision role's config (`ProviderConfig::vision`).
    pub vision: &'a RoleConfig,
    pub converter: &'a dyn ImageConverter,
    /// With `None`, scanned pages are cached as `Page::NoTextLayer` and read again on the
    /// first run that has a renderer.
    pub renderer: Option<&'a dyn PdfRenderer>,
    /// The app's cache folder. Converted images are written here under random names and
    /// removed after use. Never a folder the user added.
    pub cache_dir: &'a Path,
    pub pricing: &'a Pricing,
}

impl Extractor<'_> {
    /// Extracts `file`, or returns the cached text. A vision call's trace is stored whether
    /// it worked or not.
    pub fn extract(
        &self,
        db: &mut IndexDb,
        file: &IndexedFile,
        trace: &TraceContext,
    ) -> Result<Extraction, ExtractError> {
        let kind = FileKind::of(&file.path).ok_or(ExtractError::Unsupported)?;

        // Trust the index, not the caller: the path must be indexed, and the caller's
        // hash must be the one stored for it.
        let indexed = db
            .indexed_file(&file.path)?
            .ok_or(ExtractError::NotIndexed)?;
        if indexed.hash != file.hash {
            return Err(ExtractError::ChangedSinceIndex);
        }

        let version = extraction_version();
        if let Some(pages) = db.extraction(&indexed.hash, &version)? {
            // A scanned page cached before a renderer existed is read again now.
            let can_render_more = self.renderer.is_some() && pages.contains(&Page::NoTextLayer);
            if !can_render_more {
                return Ok(Extraction {
                    hash: indexed.hash,
                    pages,
                    from_cache: true,
                });
            }
        }

        let bytes = read_indexed(&indexed)?;

        let pages = match kind {
            FileKind::Pdf => self.pdf(db, &bytes, trace)?,
            FileKind::Png => vec![self.transcribe_page(db, &bytes, "image/png", trace)?],
            FileKind::Jpeg => vec![self.transcribe_page(db, &bytes, "image/jpeg", trace)?],
            FileKind::Heic => {
                let jpeg = self.heic_to_jpeg(&bytes)?;
                vec![self.transcribe_page(db, &jpeg, "image/jpeg", trace)?]
            }
        };

        db.store_extraction(&indexed.hash, &version, &pages)?;
        Ok(Extraction {
            hash: indexed.hash,
            pages,
            from_cache: false,
        })
    }

    /// Text-layer pages as they are; scanned pages rendered and transcribed when there is
    /// a renderer.
    fn pdf(
        &self,
        db: &IndexDb,
        bytes: &[u8],
        trace: &TraceContext,
    ) -> Result<Vec<Page>, ExtractError> {
        let mut pages = pdf_pages(bytes)?;
        let Some(renderer) = self.renderer else {
            return Ok(pages);
        };
        for (index, page) in pages.iter_mut().enumerate() {
            if *page == Page::NoTextLayer {
                let number = u32::try_from(index + 1).unwrap_or(u32::MAX);
                let png = renderer.render_page(bytes, number)?;
                *page = self.transcribe_page(db, &png, "image/png", trace)?;
            }
        }
        Ok(pages)
    }

    fn transcribe_page(
        &self,
        db: &IndexDb,
        image: &[u8],
        mime_type: &str,
        trace: &TraceContext,
    ) -> Result<Page, ExtractError> {
        let (result, record) = transcribe(
            self.provider,
            self.vision,
            image,
            mime_type,
            trace,
            self.pricing,
        );
        db.insert_trace(&record)?;
        Ok(Page::Transcribed {
            text: result?,
            prompt_version: TRANSCRIBE_PROMPT_VERSION.to_string(),
        })
    }

    /// HEIC to JPEG on our own copy in the cache folder, so the user's file is never touched
    /// and the bytes converted are the ones whose hash was checked.
    fn heic_to_jpeg(&self, bytes: &[u8]) -> Result<Vec<u8>, ExtractError> {
        fs::create_dir_all(self.cache_dir)?;
        // A fresh folder per call, so parallel extractions never share a file; dropped on
        // every path out of here, panics included.
        let work = tempfile::TempDir::new_in(self.cache_dir)?;
        let input = work.path().join("input.heic");
        let output = work.path().join("output.jpg");
        fs::write(&input, bytes)?;

        self.converter.heic_to_jpeg(&input, &output)?;
        Ok(fs::read(&output)?)
    }
}

/// Reads the file without following a symlink, checking size before reading (so a grown
/// file isn't loaded whole) and the hash after.
fn read_indexed(indexed: &IndexedFile) -> Result<Vec<u8>, ExtractError> {
    let file = open_no_follow(&indexed.path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() != indexed.size {
        return Err(ExtractError::ChangedSinceIndex);
    }
    let mut bytes = Vec::new();
    // One byte more than expected, so a file that grows while we read is caught too.
    file.take(indexed.size.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != indexed.size || blake3::hash(&bytes).to_hex().as_str() != indexed.hash
    {
        return Err(ExtractError::ChangedSinceIndex);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests;
