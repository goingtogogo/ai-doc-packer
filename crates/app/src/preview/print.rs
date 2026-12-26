//! ⌘P: prints the shown file, all its pages. It is read into memory first, so the panel can
//! stay open for as long as the user likes and the file itself is never touched.

use gpui_kit::{AppContext as _, Context, PromptLevel, Window};
use objc2::AnyThread as _;
use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::NSImage;
use objc2_foundation::{NSData, NSPoint, NSRect, NSSize, NSURL};
use objc2_pdf_kit::{PDFDisplayBox, PDFDocument, PDFPage};

use doc_packer_core::preview::PreviewFile;

use super::Preview;
use super::cache::FileVersion;
#[cfg(not(test))]
use super::print_panel::show;
use super::state::is_pdf;
#[cfg(test)]
use fake_panel::show;

/// PDFKit pushes a page off the paper's edge when both have exactly the same size, so every
/// page is made larger by this many points on each side. Too little to see.
const EXTRA: f64 = 0.1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrintError {
    /// Whoever made the PDF turned printing off.
    NotAllowed,
    CantPrint,
}

impl PrintError {
    /// What happened, and what to do next.
    fn message(self) -> (&'static str, &'static str) {
        match self {
            PrintError::NotAllowed => (
                "This PDF doesn't allow printing",
                "Ask whoever made it for a copy you can print.",
            ),
            PrintError::CantPrint => (
                "Couldn't print this file",
                "It may have just changed. Check that it opens here, then try again.",
            ),
        }
    }
}

/// The file as a PDF in memory; a photo is a PDF of one page.
pub struct PrintCopy(Retained<PDFDocument>);

// SAFETY: PDFKit documents must not be shared between threads. This one never is: a background
// thread makes it and hands over the only reference.
unsafe impl Send for PrintCopy {}

impl PrintCopy {
    /// Reads the file. Slow for a large one, so never on the main thread.
    fn read(file: &FileVersion) -> Result<PrintCopy, PrintError> {
        // Refuses what the preview can't show, such as a file that is only in iCloud.
        PreviewFile::open(&file.path).map_err(|_| PrintError::CantPrint)?;
        let copy = autoreleasepool(|_| {
            let url = NSURL::from_file_path(&file.path)?;
            let data = NSData::dataWithContentsOfURL(&url)?;
            if is_pdf(&file.path) {
                // SAFETY: plain data; PDFKit returns nothing if it can't read it.
                unsafe { PDFDocument::initWithData(PDFDocument::alloc(), &data) }
            } else {
                photo_page(&data)
            }
        })
        .ok_or(PrintError::CantPrint)?;
        // Looked up last, so an edit while it was being read is noticed.
        if FileVersion::look_up(&file.path).as_deref() != Some(file) {
            return Err(PrintError::CantPrint);
        }
        // SAFETY: a plain read.
        if !unsafe { copy.allowsPrinting() } {
            return Err(PrintError::NotAllowed);
        }
        autoreleasepool(|_| make_pages_larger(&copy));
        Ok(PrintCopy(copy))
    }

    pub fn document(&self) -> &PDFDocument {
        &self.0
    }
}

/// AppKit turns a phone photo the right way up.
fn photo_page(data: &NSData) -> Option<Retained<PDFDocument>> {
    let image = NSImage::initWithData(NSImage::alloc(), data)?;
    // SAFETY: a new document with one new page, both only used on this thread.
    unsafe {
        let page = PDFPage::initWithImage(PDFPage::alloc(), &image)?;
        let document = PDFDocument::new();
        document.insertPage_atIndex(&page, 0);
        Some(document)
    }
}

fn make_pages_larger(document: &PDFDocument) {
    // SAFETY: plain PDFKit calls on the only thread that has the document. The page numbers
    // are inside it.
    unsafe {
        for page in (0..document.pageCount()).filter_map(|page| document.pageAtIndex(page)) {
            // Both are read first: a new media box can change the crop box.
            let boxes = [PDFDisplayBox::MediaBox, PDFDisplayBox::CropBox];
            for (kind, bounds) in boxes.map(|kind| (kind, page.boundsForBox(kind))) {
                page.setBounds_forBox(
                    NSRect::new(
                        NSPoint::new(bounds.origin.x - EXTRA, bounds.origin.y - EXTRA),
                        NSSize::new(
                            bounds.size.width + 2.0 * EXTRA,
                            bounds.size.height + 2.0 * EXTRA,
                        ),
                    ),
                    kind,
                );
            }
        }
    }
}

impl Preview {
    /// Opens the print panel for the shown file. Does nothing when there is no file to see.
    pub fn print(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // An edit the column hasn't noticed yet: what prints must be what it shows.
        self.look_again(cx);
        let Some(file) = self.state.file_to_print() else {
            return;
        };
        let title = self.state.shown().map(|shown| shown.details.name.clone());
        let title = title.unwrap_or_default();
        self._print = cx.spawn_in(window, async move |this, cx| {
            let reading = cx.background_spawn(async move { PrintCopy::read(&file) });
            let result = reading.await.and_then(|copy| show(copy, &title));
            if let Err(err) = result {
                let _ = this.update_in(cx, |preview, window, cx| {
                    preview.look_again(cx);
                    let (what, next) = err.message();
                    let answer = window.prompt(PromptLevel::Info, what, Some(next), &["OK"], cx);
                    drop(answer);
                });
            }
        });
    }
}

/// Stands in for the print panel in tests: only remembers what it was asked to show.
#[cfg(test)]
pub mod fake_panel {
    use std::cell::RefCell;

    use super::{PrintCopy, PrintError};

    thread_local! {
        static SHOWN: RefCell<Vec<(String, usize)>> = const { RefCell::new(Vec::new()) };
    }

    pub fn show(copy: PrintCopy, title: &str) -> Result<(), PrintError> {
        // SAFETY: a plain read.
        let pages = unsafe { copy.document().pageCount() };
        SHOWN.with_borrow_mut(|shown| shown.push((title.to_string(), pages)));
        Ok(())
    }

    /// The title and the number of pages of every panel since the last call.
    pub fn take() -> Vec<(String, usize)> {
        SHOWN.take()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use tempfile::TempDir;

    use super::*;
    use crate::preview::test_pdf::{A4, blank_pdf, pdf_that_must_not_be_printed};

    fn read(path: &Path) -> Result<PrintCopy, PrintError> {
        PrintCopy::read(&FileVersion::look_up(path).unwrap())
    }

    fn write(dir: &TempDir, name: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
        let path = dir.path().join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    /// The width and height of a page's crop box and media box, rounded to 0.1 points.
    fn boxes(copy: &PrintCopy, page: usize) -> [(f64, f64); 2] {
        let round = |side: f64| (side * 10.0).round() / 10.0;
        [PDFDisplayBox::CropBox, PDFDisplayBox::MediaBox].map(|kind| {
            // SAFETY: plain reads; the page is in the document.
            let bounds = unsafe { copy.0.pageAtIndex(page).unwrap().boundsForBox(kind) };
            (round(bounds.size.width), round(bounds.size.height))
        })
    }

    #[test]
    fn every_page_is_in_the_copy_and_never_exactly_the_size_of_the_paper() {
        let dir = TempDir::new().unwrap();
        let pdf = blank_pdf(3, A4);
        let path = write(&dir, "a.pdf", &pdf);
        let copy = read(&path).unwrap();
        for page in 0..3 {
            assert_eq!(boxes(&copy, page), [(595.2, 842.2); 2]);
        }
        // SAFETY: a plain read.
        assert_eq!(unsafe { copy.document().pageCount() }, 3);
        assert_eq!(fs::read_to_string(&path).unwrap(), pdf);
    }

    /// Orientation 6 in a JPG's EXIF data: turn it a quarter clockwise to see it upright.
    const ON_ITS_SIDE: &[u8] = b"\xff\xe1\x00\x22Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";

    #[test]
    fn a_photo_is_one_page_the_right_way_up() {
        let dir = TempDir::new().unwrap();
        let photo = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/corpus/v1/jordan/passport-photo.jpg");
        let bytes = fs::read(photo).unwrap();
        let (start, rest) = bytes.split_at(2);
        let upright = read(&write(&dir, "a.jpg", &bytes)).unwrap();
        let turned = write(&dir, "b.jpg", [start, ON_ITS_SIDE, rest].concat());
        let turned = read(&turned).unwrap();

        // SAFETY: a plain read.
        assert_eq!(unsafe { upright.document().pageCount() }, 1);
        let (width, height) = boxes(&upright, 0)[0];
        assert_ne!(width, height);
        assert_eq!(boxes(&turned, 0)[0], (height, width));
    }

    #[test]
    fn a_pdf_that_must_not_be_printed_says_so() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("a.pdf");
        pdf_that_must_not_be_printed(&path);
        assert_eq!(read(&path).err(), Some(PrintError::NotAllowed));
    }

    #[test]
    fn a_broken_file_or_one_edited_since_is_not_printed() {
        let dir = TempDir::new().unwrap();
        for name in ["a.pdf", "a.jpg"] {
            let broken = write(&dir, name, "not a document");
            assert_eq!(read(&broken).err(), Some(PrintError::CantPrint));
        }
        let path = write(&dir, "b.pdf", blank_pdf(2, A4));
        let before = FileVersion::look_up(&path).unwrap();
        fs::write(&path, blank_pdf(3, A4)).unwrap();
        assert_eq!(PrintCopy::read(&before).err(), Some(PrintError::CantPrint));
    }
}
