use super::*;
use crate::provider::{
    ChatRequest, ChatResponse, ContentPart, ErrorKind, FinishReason, MockProvider, MockStep,
    ModelRole, ProviderConfig, Usage,
};
use crate::telemetry::Step;
use base64::Engine;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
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
            provider: &Provider::mock(&self.provider),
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
            provider: &Provider::mock(&self.provider),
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
    assert!(matches!(&extraction.pages[0], Page::Transcribed { text, .. } if text == "new text"));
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
fn a_partly_set_vision_config_still_sends_thinking_off_and_60_seconds() {
    let mut setup = Setup::new(vec![ok("PAYSLIP")]);
    let config = ProviderConfig::from_toml("[vision]\nmax_tokens = 3000\n").unwrap();
    setup.vision = config.vision;
    let file = setup.user_file("payslip-scan.png", b"png bytes");

    setup.extract(&file).unwrap();

    let body = &setup.provider.bodies()[0];
    assert_eq!(body["reasoning_effort"], "none");
    assert_eq!(body["max_tokens"], 3000);
    // Our client enforces the timeout, so it is on the request and not in the body.
    assert_eq!(setup.provider.requests()[0].timeout_secs, Some(60));
}

#[test]
fn the_vision_body_is_the_one_nebius_accepted_before_rig() {
    let mut setup = Setup::new(vec![ok("PAYSLIP")]);
    let file = setup.user_file("payslip-scan.png", b"png bytes");
    setup.extract(&file).unwrap();
    crate::provider::old_wire::assert_same_wire("vision", &setup.provider);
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

#[test]
fn pages_join_without_scanned_pages() {
    let pages = vec![
        Page::Text("one".into()),
        Page::NoTextLayer,
        Page::Transcribed {
            text: "two".into(),
            prompt_version: "transcribe-v1".into(),
        },
    ];
    assert_eq!(joined_text(&pages), "one\n\ntwo");
    assert_eq!(joined_text(&[Page::NoTextLayer, Page::NoTextLayer]), "");
}

/// Extracts a two-page scan with `provider`, which the test gives a stop check.
fn extract_two_page_scan(
    setup: &mut Setup,
    provider: &Provider,
    renderer: &dyn PdfRenderer,
) -> (IndexedFile, Result<Extraction, ExtractError>) {
    use pdf::tests::{build_pdf, save};
    let file = setup.user_file("scan.pdf", &save(&mut build_pdf(&[None, None])));
    // A stall nobody stops fails the test in seconds, not after the real 60 s.
    setup.vision.timeout_secs = 5;
    let cache_dir = setup.cache_dir();
    let extractor = Extractor {
        provider,
        vision: &setup.vision,
        converter: &setup.converter,
        renderer: Some(renderer),
        cache_dir: &cache_dir,
        pricing: &setup.pricing,
    };
    let result = extractor.extract(&mut setup.db, &file, &trace());
    (file, result)
}

#[test]
fn stop_ends_a_stalled_page_and_sends_no_more() {
    let mut setup = Setup::new(vec![MockStep::Stall, ok("never sent")]);
    let mock = setup.provider.clone();
    // Stop is pressed once the first page is with the server.
    let provider = Provider::mock(&setup.provider)
        .with_stop_check(Arc::new(move || !mock.bodies().is_empty()));
    let renderer = FakeRenderer {
        pages: Mutex::new(Vec::new()),
    };

    let (file, result) = extract_two_page_scan(&mut setup, &provider, &renderer);

    assert!(
        matches!(
            result,
            Err(ExtractError::Provider(ProviderError::Cancelled { .. }))
        ),
        "{result:?}"
    );
    assert_eq!(setup.provider.requests().len(), 1);
    assert_eq!(*renderer.pages.lock().unwrap(), [1]);
    assert_eq!(setup.error_kinds(), [ErrorKind::Cancelled]);
    // Nothing is cached, so the next run reads the whole file.
    assert_eq!(setup.cached(&file), None);
}

#[test]
fn stop_between_pages_sends_no_more() {
    /// The user presses Stop while page 2 is being rendered.
    struct StopAtPageTwo(Arc<AtomicBool>);
    impl PdfRenderer for StopAtPageTwo {
        fn render_page(&self, _pdf: &[u8], page: u32) -> Result<Vec<u8>, RenderError> {
            if page == 2 {
                self.0.store(true, Ordering::Relaxed);
            }
            Ok(b"png".to_vec())
        }
    }
    let mut setup = Setup::new(vec![ok("page 1"), ok("never sent")]);
    let stop = Arc::new(AtomicBool::new(false));
    let pressed = stop.clone();
    let provider = Provider::mock(&setup.provider)
        .with_stop_check(Arc::new(move || pressed.load(Ordering::Relaxed)));

    let (file, result) = extract_two_page_scan(&mut setup, &provider, &StopAtPageTwo(stop));

    assert!(
        matches!(
            result,
            Err(ExtractError::Provider(ProviderError::Cancelled { .. }))
        ),
        "{result:?}"
    );
    assert_eq!(setup.provider.requests().len(), 1);
    assert_eq!(setup.cached(&file), None);
}
