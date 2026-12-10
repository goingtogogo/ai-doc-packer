//! Extract (spec §7.2): turn an indexed file into text, page by page, cached by hash.
//!
//! - PDF with a text layer: text in Rust (`pdf.rs`), one entry per page.
//! - PDF page with no text layer (a scan): rendered to PNG by a `PdfRenderer` (on macOS
//!   `CoreGraphicsRenderer`, 150 dpi, `render.rs`) and transcribed. Only those pages: a
//!   typed page of the same file keeps its text. With no renderer the page stays
//!   `Page::NoTextLayer`.
//! - `.png .jpg .jpeg`: sent to the vision role for transcription (`vision.rs`).
//! - `.heic`: converted to JPEG first (`image.rs`), then transcribed.
//!
//! Results go to the `extractions` table, keyed by hash and `extraction_version()`, so
//! each file is read, and each image sent to the provider, once per extractor and prompt
//! version. A failed extraction is not cached.

pub mod image;
pub mod pdf;
pub mod render;
pub mod vision;

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::db::{DbError, IndexDb};
use crate::index::{IndexedFile, open_no_follow};
use crate::pricing::Pricing;
use crate::provider::{LlmProvider, ProviderError, RoleConfig};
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

/// Why a file could not be extracted. No variant's message holds a path, a file name or
/// document text, so the messages are safe to log. (`Provider` keeps the provider error
/// as its `source`; that one may quote the request and must not be logged.)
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
    /// The vision call failed. Its trace record was stored before this was returned.
    /// The provider error is the `source`, not part of the message: its HTTP text may
    /// quote the request (see `ProviderError::Http`).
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
    pub provider: &'a dyn LlmProvider,
    /// The vision role's config (`ProviderConfig::vision`).
    pub vision: &'a RoleConfig,
    pub converter: &'a dyn ImageConverter,
    /// Renders scanned PDF pages (`CoreGraphicsRenderer` on macOS). With `None`, scanned
    /// pages are cached as `Page::NoTextLayer` and read again on the first run that has a
    /// renderer.
    pub renderer: Option<&'a dyn PdfRenderer>,
    /// The app's cache folder. Converted images are written here under random names and
    /// removed after use. Never a folder the user added.
    pub cache_dir: &'a Path,
    pub pricing: &'a Pricing,
}

impl Extractor<'_> {
    /// Extracts `file`, or returns its cached extraction. `file` must be a row of `db`'s
    /// index with the same hash. A vision call's trace record is stored in `db` whether
    /// the call worked or not; `trace` says where it belongs.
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

    /// Converts HEIC `bytes` to JPEG bytes. The converter works on our own copy in the
    /// cache folder, so it never touches the user's file, and the bytes it reads are the
    /// ones whose hash was checked. Random names, so two extractions running at once
    /// never share a file; both files are removed on every path out of here.
    fn heic_to_jpeg(&self, bytes: &[u8]) -> Result<Vec<u8>, ExtractError> {
        fs::create_dir_all(self.cache_dir)?;
        let name = uuid::Uuid::new_v4();
        let input = self.cache_dir.join(format!("{name}.heic"));
        let output = self.cache_dir.join(format!("{name}.jpg"));
        let _cleanup = TempFiles(vec![input.clone(), output.clone()]);

        // create_new: never overwrite a file that is already there.
        let mut copy = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&input)?;
        copy.write_all(bytes)?;
        drop(copy);

        self.converter.heic_to_jpeg(&input, &output)?;
        Ok(fs::read(&output)?)
    }
}

/// Reads an indexed file's bytes and checks them against its index row.
///
/// Opened without following a symlink at the path (like the indexer), so a file swapped
/// for a link after indexing is not read. The size is checked before reading, so a file
/// that grew is not loaded whole, and the hash after.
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

/// Our own temporary files in the cache folder, removed when this goes out of scope,
/// whether the work succeeded, failed or panicked. A file that is already gone, or
/// cannot be removed, is left: it is only a cache copy under a random name.
struct TempFiles(Vec<PathBuf>);

impl Drop for TempFiles {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{
        ChatRequest, ChatResponse, ContentPart, ErrorKind, FinishReason, MockProvider, MockStep,
        ModelRole, Usage,
    };
    use crate::telemetry::Step;
    use base64::Engine;
    use std::sync::Mutex;
    use tempfile::TempDir;

    fn reply(content: &str, finish_reason: FinishReason) -> MockStep {
        MockStep::Reply(ChatResponse {
            content: content.into(),
            tool_calls: Vec::new(),
            usage: Usage {
                input_tokens: 900,
                output_tokens: 40,
                estimated: false,
            },
            finish_reason,
            latency_ms: 30,
            ttft_ms: Some(5),
        })
    }

    fn ok(content: &str) -> MockStep {
        reply(content, FinishReason::Stop)
    }

    fn trace() -> TraceContext {
        TraceContext::new_run(Step::Extract)
    }

    const FAKE_JPEG: [u8; 7] = [0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3];

    /// A converter that records what it was given and writes a tiny JPEG.
    struct FakeConverter {
        inputs: Mutex<Vec<PathBuf>>,
    }

    impl ImageConverter for FakeConverter {
        fn heic_to_jpeg(&self, input: &Path, output: &Path) -> Result<(), ConvertError> {
            self.inputs.lock().unwrap().push(input.to_path_buf());
            fs::write(output, FAKE_JPEG).unwrap();
            Ok(())
        }
    }

    /// A converter that writes half a file and then fails, like a crashed `sips`.
    struct FailingConverter;

    impl ImageConverter for FailingConverter {
        fn heic_to_jpeg(&self, _input: &Path, output: &Path) -> Result<(), ConvertError> {
            fs::write(output, b"half").unwrap();
            Err(ConvertError::Failed { code: Some(1) })
        }
    }

    /// A renderer that returns a fixed "PNG" per page and records the page numbers.
    struct FakeRenderer {
        pages: Mutex<Vec<u32>>,
    }

    impl PdfRenderer for FakeRenderer {
        fn render_page(&self, _pdf: &[u8], page: u32) -> Result<Vec<u8>, RenderError> {
            self.pages.lock().unwrap().push(page);
            Ok(format!("png of page {page}").into_bytes())
        }
    }

    /// Everything an extraction test needs: a temp folder with a user folder (`docs`,
    /// indexed) and a cache folder, a database, and the mock's script.
    struct Setup {
        dir: TempDir,
        db: IndexDb,
        provider: MockProvider,
        vision: RoleConfig,
        converter: FakeConverter,
        pricing: Pricing,
    }

    impl Setup {
        fn new(script: Vec<MockStep>) -> Setup {
            Setup {
                dir: TempDir::new().unwrap(),
                db: IndexDb::open_in_memory().unwrap(),
                provider: MockProvider::new(script),
                vision: RoleConfig::default_for(ModelRole::Vision),
                converter: FakeConverter {
                    inputs: Mutex::new(Vec::new()),
                },
                pricing: Pricing::bundled().unwrap(),
            }
        }

        fn docs(&self) -> PathBuf {
            self.dir.path().join("docs")
        }

        fn cache_dir(&self) -> PathBuf {
            self.dir.path().join("cache")
        }

        /// Writes a file into the user folder, re-indexes it, and returns its index row.
        fn user_file(&mut self, name: &str, bytes: &[u8]) -> IndexedFile {
            let docs = self.docs();
            fs::create_dir_all(&docs).unwrap();
            let path = docs.join(name);
            fs::write(&path, bytes).unwrap();
            self.db.reindex(&[&docs]).unwrap();
            self.db.indexed_file(&path).unwrap().unwrap()
        }

        fn corpus_file(&mut self, rel: &str) -> IndexedFile {
            let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/corpus/v1")
                .join(rel);
            let name = source.file_name().unwrap().to_str().unwrap().to_owned();
            self.user_file(&name, &fs::read(&source).unwrap())
        }

        fn extract(&mut self, file: &IndexedFile) -> Result<Extraction, ExtractError> {
            let cache_dir = self.cache_dir();
            let extractor = Extractor {
                provider: &self.provider,
                vision: &self.vision,
                converter: &self.converter,
                renderer: None,
                cache_dir: &cache_dir,
                pricing: &self.pricing,
            };
            extractor.extract(&mut self.db, file, &trace())
        }

        fn extract_with(
            &mut self,
            file: &IndexedFile,
            converter: &dyn ImageConverter,
            renderer: Option<&dyn PdfRenderer>,
        ) -> Result<Extraction, ExtractError> {
            let cache_dir = self.cache_dir();
            let extractor = Extractor {
                provider: &self.provider,
                vision: &self.vision,
                converter,
                renderer,
                cache_dir: &cache_dir,
                pricing: &self.pricing,
            };
            extractor.extract(&mut self.db, file, &trace())
        }

        fn cached(&self, file: &IndexedFile) -> Option<Vec<Page>> {
            self.db
                .extraction(&file.hash, &extraction_version())
                .unwrap()
        }

        fn error_kinds(&self) -> Vec<ErrorKind> {
            let stored = self.db.traces().unwrap().traces;
            stored.into_iter().map(|record| record.error_kind).collect()
        }

        /// Files left in the cache folder.
        fn cache_files(&self) -> usize {
            match fs::read_dir(self.cache_dir()) {
                Ok(entries) => entries.count(),
                Err(_) => 0,
            }
        }
    }

    /// The single image part of `request`: its mime type and decoded bytes.
    fn image_part(request: &ChatRequest) -> (String, Vec<u8>) {
        let images: Vec<(String, Vec<u8>)> = request
            .messages
            .iter()
            .flat_map(|message| &message.content)
            .filter_map(|part| match part {
                ContentPart::Image {
                    mime_type,
                    data_base64,
                } => Some((
                    mime_type.clone(),
                    base64::engine::general_purpose::STANDARD
                        .decode(data_base64)
                        .unwrap(),
                )),
                ContentPart::Text { .. } => None,
            })
            .collect();
        assert_eq!(images.len(), 1);
        images[0].clone()
    }

    #[test]
    fn file_kind_comes_from_the_extension_in_any_case() {
        assert_eq!(FileKind::of(Path::new("a.pdf")), Some(FileKind::Pdf));
        assert_eq!(FileKind::of(Path::new("a.PDF")), Some(FileKind::Pdf));
        assert_eq!(FileKind::of(Path::new("a.png")), Some(FileKind::Png));
        assert_eq!(FileKind::of(Path::new("a.jpg")), Some(FileKind::Jpeg));
        assert_eq!(FileKind::of(Path::new("a.JPEG")), Some(FileKind::Jpeg));
        assert_eq!(
            FileKind::of(Path::new("IMG_0412.HEIC")),
            Some(FileKind::Heic)
        );
        assert_eq!(FileKind::of(Path::new("notes.txt")), None);
        assert_eq!(FileKind::of(Path::new("no-extension")), None);
    }

    #[test]
    fn the_cache_version_names_the_extractor_and_the_prompt() {
        assert_eq!(extraction_version(), "extract-v1+transcribe-v1");
    }

    #[test]
    fn a_text_pdf_is_read_locally_and_cached() {
        let mut setup = Setup::new(Vec::new());
        let file = setup.corpus_file("priya/p60-2025-26.pdf");

        let first = setup.extract(&file).unwrap();
        let second = setup.extract(&file).unwrap();

        assert!(!first.from_cache);
        assert!(matches!(&first.pages[0], Page::Text(text) if text.contains("Priya Sampleton")));
        assert!(second.from_cache);
        assert_eq!(second.pages, first.pages);
        // No model call and no trace for a text layer.
        assert!(setup.provider.requests().is_empty());
        assert!(setup.error_kinds().is_empty());
    }

    #[test]
    fn a_file_outside_the_index_is_refused() {
        let mut setup = Setup::new(Vec::new());
        // A real PDF with a correct hash, but in a folder the user never added.
        let elsewhere = setup.dir.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        let path = elsewhere.join("p60.pdf");
        fs::write(&path, b"%PDF-1.4 not indexed").unwrap();
        let unindexed = crate::index::hash_file(&path).unwrap();

        let result = setup.extract(&unindexed);

        assert!(matches!(result, Err(ExtractError::NotIndexed)));
        assert_eq!(
            setup
                .db
                .extraction(&unindexed.hash, &extraction_version())
                .unwrap(),
            None
        );
    }

    #[test]
    fn a_hash_that_differs_from_the_index_is_refused() {
        let mut setup = Setup::new(vec![ok("unused")]);
        let mut file = setup.user_file("photo.png", b"png");
        file.hash = "0".repeat(64);

        let result = setup.extract(&file);

        assert!(matches!(result, Err(ExtractError::ChangedSinceIndex)));
        assert!(setup.provider.requests().is_empty());
    }

    #[test]
    fn a_file_whose_size_changed_since_indexing_is_refused() {
        let mut setup = Setup::new(Vec::new());
        let file = setup.user_file("photo.png", b"before");
        fs::write(&file.path, b"after, and longer").unwrap();

        let result = setup.extract(&file);

        assert!(matches!(result, Err(ExtractError::ChangedSinceIndex)));
        assert!(setup.provider.requests().is_empty());
    }

    #[test]
    fn a_file_with_the_same_size_but_other_bytes_is_refused() {
        let mut setup = Setup::new(Vec::new());
        let file = setup.user_file("photo.png", b"before");
        fs::write(&file.path, b"BEFORE").unwrap();

        let result = setup.extract(&file);

        assert!(matches!(result, Err(ExtractError::ChangedSinceIndex)));
        assert!(setup.provider.requests().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_file_swapped_for_a_symlink_is_not_followed() {
        let mut setup = Setup::new(vec![ok("unused")]);
        let file = setup.user_file("photo.png", b"png");
        // Same bytes outside the user's folders, then the indexed path becomes a link.
        let outside = setup.dir.path().join("outside.png");
        fs::write(&outside, b"png").unwrap();
        fs::remove_file(&file.path).unwrap();
        std::os::unix::fs::symlink(&outside, &file.path).unwrap();

        let result = setup.extract(&file);

        assert!(matches!(result, Err(ExtractError::Io(_))));
        assert!(setup.provider.requests().is_empty());
    }

    #[test]
    fn a_scanned_pdf_without_a_renderer_is_cached_as_no_text_layer() {
        let mut setup = Setup::new(Vec::new());
        let file = setup.corpus_file("priya/Scan 14.pdf");

        let extraction = setup.extract(&file).unwrap();
        let again = setup.extract(&file).unwrap();

        assert!(extraction.pages.iter().all(|p| *p == Page::NoTextLayer));
        assert_eq!(setup.cached(&file), Some(extraction.pages));
        assert!(again.from_cache);
        assert!(setup.provider.requests().is_empty());
    }

    #[test]
    fn scanned_pages_are_read_again_once_a_renderer_exists() {
        let mut setup = Setup::new(Vec::new());
        let file = setup.corpus_file("priya/Scan 14.pdf");
        let first = setup.extract(&file).unwrap();
        let page_count = first.pages.len();
        let script: Vec<MockStep> = (1..=page_count).map(|n| ok(&format!("page {n}"))).collect();
        setup.provider = MockProvider::new(script);
        let renderer = FakeRenderer {
            pages: Mutex::new(Vec::new()),
        };
        let converter = FakeConverter {
            inputs: Mutex::new(Vec::new()),
        };

        let rendered = setup
            .extract_with(&file, &converter, Some(&renderer))
            .unwrap();
        let cached = setup
            .extract_with(&file, &converter, Some(&renderer))
            .unwrap();

        assert!(!rendered.from_cache);
        let expected: Vec<u32> = (1..=page_count as u32).collect();
        assert_eq!(*renderer.pages.lock().unwrap(), expected);
        assert_eq!(
            rendered.pages[0],
            Page::Transcribed {
                text: "page 1".into(),
                prompt_version: "transcribe-v1".into(),
            }
        );
        let requests = setup.provider.requests();
        assert_eq!(requests.len(), page_count);
        assert_eq!(
            image_part(&requests[0]),
            ("image/png".into(), b"png of page 1".to_vec())
        );
        // Once rendered, the cache is used again and nothing more is rendered.
        assert!(cached.from_cache);
        assert_eq!(renderer.pages.lock().unwrap().len(), page_count);
    }

    #[test]
    fn only_the_scanned_page_of_a_mixed_pdf_is_rendered() {
        use pdf::tests::{build_pdf, save};
        let mixed = save(&mut build_pdf(&[
            Some("Letter page one"),
            None,
            Some("Page three"),
        ]));
        let mut setup = Setup::new(vec![ok("APPENDED SCAN")]);
        let file = setup.user_file("letter.pdf", &mixed);
        let renderer = FakeRenderer {
            pages: Mutex::new(Vec::new()),
        };
        let converter = FakeConverter {
            inputs: Mutex::new(Vec::new()),
        };

        let pages = setup
            .extract_with(&file, &converter, Some(&renderer))
            .unwrap()
            .pages;

        assert_eq!(*renderer.pages.lock().unwrap(), [2]);
        assert_eq!(setup.provider.requests().len(), 1);
        assert!(matches!(&pages[0], Page::Text(text) if text.contains("Letter page one")));
        assert_eq!(
            pages[1],
            Page::Transcribed {
                text: "APPENDED SCAN".into(),
                prompt_version: "transcribe-v1".into(),
            }
        );
        assert!(matches!(&pages[2], Page::Text(text) if text.contains("Page three")));
    }

    #[test]
    fn a_render_error_sends_nothing_and_caches_nothing() {
        struct Broken;
        impl PdfRenderer for Broken {
            fn render_page(&self, _pdf: &[u8], page: u32) -> Result<Vec<u8>, RenderError> {
                Err(RenderError::PageMissing { page })
            }
        }
        let mut setup = Setup::new(Vec::new());
        let file = setup.corpus_file("priya/Scan 14.pdf");
        let converter = FakeConverter {
            inputs: Mutex::new(Vec::new()),
        };

        let result = setup.extract_with(&file, &converter, Some(&Broken));

        assert!(matches!(
            result,
            Err(ExtractError::Render(RenderError::PageMissing { page: 1 }))
        ));
        assert!(setup.provider.requests().is_empty());
        assert_eq!(setup.cached(&file), None);
    }

    #[test]
    fn a_failed_page_transcription_fails_the_whole_file() {
        use pdf::tests::{build_pdf, save};
        let two_scans = save(&mut build_pdf(&[None, None]));
        let mut setup = Setup::new(vec![ok("PAGE 1"), MockStep::Timeout]);
        let file = setup.user_file("two-scans.pdf", &two_scans);
        let renderer = FakeRenderer {
            pages: Mutex::new(Vec::new()),
        };
        let converter = FakeConverter {
            inputs: Mutex::new(Vec::new()),
        };

        let result = setup.extract_with(&file, &converter, Some(&renderer));

        assert!(matches!(result, Err(ExtractError::Provider(_))));
        assert_eq!(setup.cached(&file), None);
    }

    #[test]
    fn a_new_prompt_or_extractor_version_misses_the_cache() {
        let mut setup = Setup::new(vec![ok("new text")]);
        let file = setup.user_file("receipt.jpg", b"jpeg bytes");
        let old = [Page::Transcribed {
            text: "old text".into(),
            prompt_version: "transcribe-v0".into(),
        }];
        setup
            .db
            .store_extraction(&file.hash, "extract-v1+transcribe-v0", &old)
            .unwrap();

        let extraction = setup.extract(&file).unwrap();

        assert!(!extraction.from_cache);
        assert_eq!(setup.provider.requests().len(), 1);
        assert!(
            matches!(&extraction.pages[0], Page::Transcribed { text, .. } if text == "new text")
        );
    }

    #[test]
    fn a_png_is_transcribed_with_the_prompt_file_and_traced() {
        let mut setup = Setup::new(vec![ok("  PAYSLIP\nNet pay 1,234.00 \n")]);
        let file = setup.user_file("payslip-scan.png", b"png bytes");

        let extraction = setup.extract(&file).unwrap();

        assert_eq!(
            extraction.pages,
            [Page::Transcribed {
                text: "PAYSLIP\nNet pay 1,234.00".into(),
                prompt_version: "transcribe-v1".into(),
            }]
        );
        let requests = setup.provider.requests();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.model, setup.vision.model);
        assert_eq!(request.prompt_version.as_deref(), Some("transcribe-v1"));
        assert_eq!(request.max_tokens, Some(setup.vision.max_tokens));
        let prompt = match &request.messages[0].content[0] {
            ContentPart::Text { text } => text.clone(),
            other => panic!("expected the prompt first, got {other:?}"),
        };
        assert_eq!(prompt, TRANSCRIBE_PROMPT);
        assert_eq!(
            image_part(request),
            ("image/png".into(), b"png bytes".to_vec())
        );

        let traces = setup.db.traces().unwrap().traces;
        assert_eq!(traces.len(), 1);
        assert_eq!(traces[0].step, Step::Extract);
        assert_eq!(traces[0].prompt_version.as_deref(), Some("transcribe-v1"));
        assert_eq!(traces[0].error_kind, ErrorKind::Ok);
    }

    #[test]
    fn a_cached_image_is_not_sent_again() {
        let mut setup = Setup::new(vec![ok("RECEIPT")]);
        let file = setup.user_file("receipt.jpg", b"jpeg bytes");

        setup.extract(&file).unwrap();
        let again = setup.extract(&file).unwrap();

        assert!(again.from_cache);
        assert_eq!(setup.provider.requests().len(), 1);
        assert_eq!(image_part(&setup.provider.requests()[0]).0, "image/jpeg");
    }

    #[test]
    fn a_copy_with_the_same_hash_uses_the_cache() {
        let mut setup = Setup::new(vec![ok("RECEIPT")]);
        let original = setup.user_file("receipt.jpg", b"same bytes");
        let copy = setup.user_file("receipt (1).jpg", b"same bytes");

        setup.extract(&original).unwrap();
        let from_copy = setup.extract(&copy).unwrap();

        assert!(from_copy.from_cache);
        assert_eq!(setup.provider.requests().len(), 1);
    }

    #[test]
    fn a_heic_is_converted_in_the_cache_folder_and_sent_as_jpeg() {
        let mut setup = Setup::new(vec![ok("BRP"), ok("BRP 2")]);
        let file = setup.user_file("IMG_0001.HEIC", b"heic bytes");
        let other = setup.user_file("IMG_0002.HEIC", b"other heic");

        let extraction = setup.extract(&file).unwrap();
        setup.extract(&other).unwrap();

        assert!(matches!(&extraction.pages[0], Page::Transcribed { text, .. } if text == "BRP"));
        assert_eq!(
            image_part(&setup.provider.requests()[0]),
            ("image/jpeg".into(), FAKE_JPEG.to_vec())
        );
        // The converter got our copies in the cache folder, each under its own name,
        // never the user's file.
        let inputs = setup.converter.inputs.lock().unwrap().clone();
        assert_eq!(inputs.len(), 2);
        assert_ne!(inputs[0], inputs[1]);
        assert!(
            inputs
                .iter()
                .all(|input| input.starts_with(setup.cache_dir()))
        );
        // The user's file is untouched and the temporary copies are gone.
        assert_eq!(fs::read(&file.path).unwrap(), b"heic bytes");
        assert_eq!(setup.cache_files(), 0);
    }

    #[test]
    fn a_failed_conversion_removes_its_temp_files_and_sends_nothing() {
        let mut setup = Setup::new(Vec::new());
        let file = setup.user_file("IMG_0002.heic", b"heic bytes");

        let result = setup.extract_with(&file, &FailingConverter, None);

        assert!(matches!(
            result,
            Err(ExtractError::Convert(ConvertError::Failed { .. }))
        ));
        assert_eq!(setup.cache_files(), 0);
        assert!(setup.provider.requests().is_empty());
        assert_eq!(setup.cached(&file), None);
    }

    #[test]
    fn a_provider_error_is_traced_and_not_cached() {
        let mut setup = Setup::new(vec![MockStep::Timeout, ok("OK")]);
        let file = setup.user_file("photo.png", b"png");

        let first = setup.extract(&file);
        let second = setup.extract(&file).unwrap();

        assert!(matches!(
            first,
            Err(ExtractError::Provider(ProviderError::Timeout))
        ));
        // The caller's retry reaches the model again, since nothing was cached.
        assert!(!second.from_cache);
        assert_eq!(setup.error_kinds(), [ErrorKind::Timeout, ErrorKind::Ok]);
    }

    #[test]
    fn a_cut_off_transcription_is_an_error_and_not_cached() {
        let mut setup = Setup::new(vec![reply("PAYSLIP Net pa", FinishReason::Length)]);
        let file = setup.user_file("photo.png", b"png");

        let result = setup.extract(&file);

        assert!(matches!(result, Err(ExtractError::TranscriptionCutOff)));
        assert_eq!(setup.cached(&file), None);
        assert_eq!(setup.error_kinds(), [ErrorKind::Length]);
    }

    #[test]
    fn an_unsupported_type_is_refused_before_reading() {
        let mut setup = Setup::new(Vec::new());
        // The indexer skips this type, so the row is built by hand.
        let mut file = setup.user_file("photo.png", b"png");
        file.path = setup.docs().join("notes.txt");

        assert!(matches!(
            setup.extract(&file),
            Err(ExtractError::Unsupported)
        ));
    }

    #[test]
    fn errors_never_name_the_file() {
        let mut setup = Setup::new(vec![MockStep::Http {
            status: 400,
            message: "bad request about Alex-Example-passport".into(),
        }]);
        let file = setup.user_file("Alex-Example-passport.png", b"png");

        let message = setup.extract(&file).unwrap_err().to_string();

        assert!(!message.contains("Alex"), "{message}");
    }
}
