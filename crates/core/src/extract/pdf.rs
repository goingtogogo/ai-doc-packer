//! PDF text layer to text, one entry per page (spec §7.2; docs/spikes/scanned-pdf.md §7.2).
//!
//! Pages are kept apart because a PDF can mix typed pages with scanned ones (a scan
//! appended to a letter). A page with no text is reported as `Page::NoTextLayer`, so only
//! that page needs rendering, not the whole file.

use std::cell::Cell;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Once;

use pdf_extract::{Document, OutputError, PlainTextOutput, output_doc_page};

use super::{ExtractError, Page};

/// The text of every page of the PDF in `bytes`, in page order.
///
/// A password-protected PDF is `ExtractError::PdfLocked`, never a list of empty pages:
/// empty pages would be rendered as blank images and sent to the model (spike §7.4).
/// A page that fails to read fails the whole file, so no page is silently dropped.
pub fn pdf_pages(bytes: &[u8]) -> Result<Vec<Page>, ExtractError> {
    // pdf-extract calls `unwrap()` inside on some malformed files (for example a page
    // with no MediaBox). These are the user's files, not ours, so one odd PDF must not
    // crash the app: a panic becomes an "unreadable" error for that file only.
    install_quiet_hook();
    QUIET_PANICS.with(|quiet| quiet.set(true));
    let outcome = panic::catch_unwind(AssertUnwindSafe(|| read_pages(bytes)));
    QUIET_PANICS.with(|quiet| quiet.set(false));
    match outcome {
        Ok(result) => result,
        Err(_) => Err(ExtractError::PdfUnreadable),
    }
}

thread_local! {
    /// True while this thread is inside `pdf_pages`. Per thread, so a panic anywhere else
    /// in the app (another thread, or after the call) is still printed as usual.
    static QUIET_PANICS: Cell<bool> = const { Cell::new(false) };
}

static QUIET_HOOK: Once = Once::new();

/// Wraps the panic hook once, so a pdf-extract panic caught above prints nothing.
///
/// The default hook prints the panic message to stderr, and that message comes from
/// inside the parser: it can quote values read from the file. A panic hook is global, so
/// rather than swap it per call (which would race with other threads), the wrapper is
/// installed once and stays silent only while `QUIET_PANICS` is set on the panicking
/// thread. Every other panic goes to the hook that was there before.
fn install_quiet_hook() {
    QUIET_HOOK.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if !QUIET_PANICS.with(Cell::get) {
                previous(info);
            }
        }));
    });
}

fn read_pages(bytes: &[u8]) -> Result<Vec<Page>, ExtractError> {
    let mut doc = Document::load_mem(bytes).map_err(|_| ExtractError::PdfUnreadable)?;

    // Many PDFs are "encrypted" with an empty user password only to set permissions;
    // those open without asking. Anything else needs a password we never ask for.
    if doc.is_encrypted() && doc.decrypt("").is_err() {
        return Err(ExtractError::PdfLocked);
    }

    let page_numbers: Vec<u32> = doc.get_pages().keys().copied().collect();
    if page_numbers.is_empty() {
        return Err(ExtractError::PdfUnreadable);
    }

    let mut pages = Vec::new();
    for number in page_numbers {
        let text = page_text(&doc, number).map_err(|_| ExtractError::PdfUnreadable)?;
        // A scanned page has no text objects, so it comes out as nothing or as line
        // breaks only.
        if text.trim().is_empty() {
            pages.push(Page::NoTextLayer);
        } else {
            pages.push(Page::Text(text));
        }
    }
    Ok(pages)
}

fn page_text(doc: &Document, number: u32) -> Result<String, OutputError> {
    let mut text = String::new();
    {
        let mut output = PlainTextOutput::new(&mut text);
        output_doc_page(doc, &mut output, number)?;
    }
    Ok(text)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::path::PathBuf;

    fn corpus(rel: &str) -> Vec<u8> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/corpus/v1")
            .join(rel);
        std::fs::read(path).unwrap()
    }

    fn texts(pages: &[Page]) -> Vec<&str> {
        pages
            .iter()
            .map(|page| match page {
                Page::Text(text) => text.as_str(),
                _ => panic!("expected a text page, got {page:?}"),
            })
            .collect()
    }

    #[test]
    fn a_typed_pdf_gives_text_for_each_page() {
        let pages = pdf_pages(&corpus("priya/p60-2025-26.pdf")).unwrap();
        let all = texts(&pages).join("\n");
        // Chromium's letter spacing comes out as extra spaces in some headings ("P 6 0"),
        // so check plain body lines.
        assert!(all.contains("Priya Sampleton"), "text was: {all}");
        assert!(all.contains("Final tax code 1257L"), "text was: {all}");
    }

    #[test]
    fn a_scanned_pdf_has_no_text_layer_on_any_page() {
        let pages = pdf_pages(&corpus("priya/Scan 14.pdf")).unwrap();
        assert!(!pages.is_empty());
        assert!(pages.iter().all(|page| *page == Page::NoTextLayer));
    }

    #[test]
    fn every_corpus_pdf_reads_without_error() {
        // Guards against pdf-extract failing or panicking on how the generator writes
        // PDFs: every committed PDF must give at least one page.
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/corpus/v1");
        let mut checked = 0;
        for entry in walkdir::WalkDir::new(&root) {
            let entry = entry.unwrap();
            let is_pdf = entry
                .path()
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"));
            if !is_pdf {
                continue;
            }
            let bytes = std::fs::read(entry.path()).unwrap();
            let pages =
                pdf_pages(&bytes).unwrap_or_else(|err| panic!("{}: {err}", entry.path().display()));
            assert!(!pages.is_empty());
            checked += 1;
        }
        assert!(checked > 20, "only {checked} PDFs found");
    }

    /// A small PDF built in the test: one page per entry, typed text for `Some`, an empty
    /// page (like a scan: no text objects) for `None`.
    pub(crate) fn build_pdf(pages: &[Option<&str>]) -> Document {
        build_pdf_with(pages, true)
    }

    fn build_pdf_with(pages: &[Option<&str>], media_box: bool) -> Document {
        use pdf_extract::{Dictionary, Object, Stream};

        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let mut font = Dictionary::new();
        font.set("Type", Object::Name(b"Font".to_vec()));
        font.set("Subtype", Object::Name(b"Type1".to_vec()));
        font.set("BaseFont", Object::Name(b"Helvetica".to_vec()));
        let font_id = doc.add_object(font);
        let mut fonts = Dictionary::new();
        fonts.set("F1", Object::Reference(font_id));
        let mut resources = Dictionary::new();
        resources.set("Font", Object::Dictionary(fonts));
        let resources_id = doc.add_object(resources);

        let mut kids = Vec::new();
        for text in pages {
            let content = match text {
                Some(text) => format!("BT /F1 12 Tf 72 720 Td ({text}) Tj ET"),
                None => String::new(),
            };
            let content_id = doc.add_object(Stream::new(Dictionary::new(), content.into_bytes()));
            let mut page = Dictionary::new();
            page.set("Type", Object::Name(b"Page".to_vec()));
            page.set("Parent", Object::Reference(pages_id));
            page.set("Contents", Object::Reference(content_id));
            page.set("Resources", Object::Reference(resources_id));
            if media_box {
                page.set(
                    "MediaBox",
                    Object::Array(vec![0.into(), 0.into(), 595.into(), 842.into()]),
                );
            }
            kids.push(Object::Reference(doc.add_object(page)));
        }
        let mut tree = Dictionary::new();
        tree.set("Type", Object::Name(b"Pages".to_vec()));
        tree.set("Count", Object::Integer(kids.len() as i64));
        tree.set("Kids", Object::Array(kids));
        doc.objects.insert(pages_id, Object::Dictionary(tree));
        let mut catalog = Dictionary::new();
        catalog.set("Type", Object::Name(b"Catalog".to_vec()));
        catalog.set("Pages", Object::Reference(pages_id));
        let catalog_id = doc.add_object(catalog);
        doc.trailer.set("Root", Object::Reference(catalog_id));
        // Encryption keys are derived from the file ID, so the locked-PDF tests need one.
        let id = Object::String(
            b"synthetic-test-id".to_vec(),
            pdf_extract::StringFormat::Literal,
        );
        doc.trailer.set("ID", Object::Array(vec![id.clone(), id]));
        doc
    }

    pub(crate) fn save(doc: &mut Document) -> Vec<u8> {
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn a_mixed_pdf_keeps_typed_and_scanned_pages_apart() {
        let mut doc = build_pdf(&[Some("Letter page one"), None, Some("Letter page three")]);
        let pages = pdf_pages(&save(&mut doc)).unwrap();

        assert_eq!(pages.len(), 3);
        assert!(matches!(&pages[0], Page::Text(text) if text.contains("Letter page one")));
        assert_eq!(pages[1], Page::NoTextLayer);
        assert!(matches!(&pages[2], Page::Text(text) if text.contains("Letter page three")));
    }

    #[test]
    fn a_password_locked_pdf_is_locked_not_blank() {
        use pdf_extract::{EncryptionState, EncryptionVersion, Permissions};

        let mut doc = build_pdf(&[Some("Secret page")]);
        let version = EncryptionVersion::V2 {
            document: &doc,
            owner_password: "owner",
            user_password: "user",
            key_length: 128,
            permissions: Permissions::all(),
        };
        let state = EncryptionState::try_from(version).unwrap();
        doc.encrypt(&state).unwrap();

        let result = pdf_pages(&save(&mut doc));

        assert!(matches!(result, Err(ExtractError::PdfLocked)));
    }

    #[test]
    fn a_pdf_with_an_empty_user_password_opens() {
        use pdf_extract::{EncryptionState, EncryptionVersion, Permissions};

        // Permissions-only encryption: anyone can open it, so we read it.
        let mut doc = build_pdf(&[Some("Open page")]);
        let version = EncryptionVersion::V2 {
            document: &doc,
            owner_password: "owner",
            user_password: "",
            key_length: 128,
            permissions: Permissions::PRINTABLE,
        };
        let state = EncryptionState::try_from(version).unwrap();
        doc.encrypt(&state).unwrap();

        let pages = pdf_pages(&save(&mut doc)).unwrap();

        assert!(matches!(&pages[0], Page::Text(text) if text.contains("Open page")));
    }

    #[test]
    fn a_pdf_that_makes_the_parser_panic_is_unreadable() {
        // No MediaBox: pdf-extract `expect`s one and panics.
        let mut doc = build_pdf_with(&[Some("No media box")], false);
        let bytes = save(&mut doc);
        // The parser really panics on it (not just an error), so this covers catch_unwind.
        install_quiet_hook();
        QUIET_PANICS.with(|quiet| quiet.set(true));
        let raw = panic::catch_unwind(|| read_pages(&bytes));
        QUIET_PANICS.with(|quiet| quiet.set(false));
        assert!(raw.is_err(), "expected a panic");

        let result = pdf_pages(&bytes);

        assert!(matches!(result, Err(ExtractError::PdfUnreadable)));
        // Quiet mode ends with the call, so later panics on this thread print again.
        assert!(!QUIET_PANICS.with(Cell::get));
    }

    #[test]
    fn bytes_that_are_not_a_pdf_are_unreadable() {
        let result = pdf_pages(b"not a pdf at all");
        assert!(matches!(result, Err(ExtractError::PdfUnreadable)));
    }
}
