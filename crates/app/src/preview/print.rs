//! ⌘P: prints the shown file, all its pages. It is read into memory first, so the panel can
//! stay open for as long as the user likes and the file itself is never touched.

use gpui_kit::{AppContext as _, Context, PromptLevel, Window};
use objc2::AnyThread as _;
use objc2::rc::Retained;
use objc2_app_kit::NSImage;
use objc2_foundation::{NSData, NSPoint, NSRect, NSSize, NSURL};
use objc2_pdf_kit::{PDFDisplayBox, PDFDocument, PDFPage};

use doc_packer_core::preview::{PreviewFile, guarded};

use super::Preview;
use super::cache::FileVersion;
use super::form::ToFill;
use super::form_layer::TEXT_REFUSED;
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
    /// The column shows it, but macOS would close the app when it prints the note.
    DamagedNote,
    /// The text in a box can't go into the PDF, so the paper would lack it.
    TextRefused,
    /// The same for a tick or a choice, which then goes back.
    BoxRefused,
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
                "Check that it opens here, then try again.",
            ),
            PrintError::DamagedNote => (
                "This PDF can't be printed from here, as a note in it is damaged",
                "Ask whoever made it for a new copy.",
            ),
            PrintError::TextRefused => ("Nothing was printed", TEXT_REFUSED),
            PrintError::BoxRefused => (
                "Nothing was printed, as one box can't be filled in",
                "Check the form, then print again.",
            ),
        }
    }
}

/// The file as a PDF in memory; a photo is a PDF of one page.
pub struct PrintCopy(Retained<PDFDocument>);

// SAFETY: PDFKit documents must not be used by two threads at once. A background thread makes
// this one and hands over the only reference; once macOS prints it, our code is done with it.
unsafe impl Send for PrintCopy {}

impl PrintCopy {
    /// The form with what the user filled in. As slow as `read`.
    fn filled(form: &ToFill) -> Result<PrintCopy, PrintError> {
        let made = form.make();
        if made.refused.iter().any(|id| form.is_text(*id)) {
            return Err(PrintError::TextRefused);
        }
        let whole = made.filled.filter(|_| made.refused.is_empty());
        let filled = whole.ok_or(PrintError::BoxRefused)?;
        // The notes were all drawn when it was filled in.
        PrintCopy::ready(guarded(|| from_data(&NSData::with_bytes(&filled.pdf.0))).flatten())
    }

    /// Reads the file. Slow for a large one, so never on the main thread.
    fn read(file: &FileVersion) -> Result<PrintCopy, PrintError> {
        // Refuses what the preview can't show, such as a file that is only in iCloud.
        let shown = PreviewFile::open(&file.path).map_err(|_| PrintError::CantPrint)?;
        // A photo that was cut short opens, and only drawing it tells.
        if !is_pdf(&file.path) {
            shown.draw(0, 100, 0).map_err(|_| PrintError::CantPrint)?;
        }
        if !shown.can_draw_notes() {
            return Err(PrintError::DamagedNote);
        }
        let copy = guarded(|| {
            let url = NSURL::from_file_path(&file.path)?;
            let data = NSData::dataWithContentsOfURL(&url)?;
            if is_pdf(&file.path) {
                from_data(&data)
            } else {
                photo_page(&data)
            }
        })
        .flatten();
        // Looked up last, so an edit while it was being read is noticed.
        if FileVersion::look_up(&file.path).as_deref() != Some(file) {
            return Err(PrintError::CantPrint);
        }
        PrintCopy::ready(copy)
    }

    fn ready(copy: Option<Retained<PDFDocument>>) -> Result<PrintCopy, PrintError> {
        let copy = copy.ok_or(PrintError::CantPrint)?;
        // SAFETY: a plain read.
        let allowed = guarded(|| unsafe { copy.allowsPrinting() });
        if !allowed.ok_or(PrintError::CantPrint)? {
            return Err(PrintError::NotAllowed);
        }
        guarded(|| make_pages_larger(&copy)).ok_or(PrintError::CantPrint)?;
        Ok(PrintCopy(copy))
    }

    pub fn document(&self) -> &PDFDocument {
        &self.0
    }
}

fn from_data(data: &NSData) -> Option<Retained<PDFDocument>> {
    // SAFETY: plain data; PDFKit returns nothing if it can't read it.
    unsafe { PDFDocument::initWithData(PDFDocument::alloc(), data) }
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
        let form = self.state.to_fill();
        let is_refused = self.has_refused_text();
        let title = self.state.shown().map(|shown| shown.details.name.clone());
        let title = title.unwrap_or_default();
        self._print = cx.spawn_in(window, async move |this, cx| {
            let reading = cx.background_spawn(async move {
                match form {
                    _ if is_refused => Err(PrintError::TextRefused),
                    Some(form) => PrintCopy::filled(&form),
                    None => PrintCopy::read(&file),
                }
            });
            let result = reading.await.and_then(|copy| show(copy, &title));
            if let Err(err) = result {
                let _ = this.update_in(cx, |_, window, cx| {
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
        static LAST: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    }

    pub fn show(copy: PrintCopy, title: &str) -> Result<(), PrintError> {
        // SAFETY: a plain read.
        let pages = unsafe { copy.document().pageCount() };
        // SAFETY: as above.
        let pdf = unsafe { copy.document().dataRepresentation() };
        LAST.set(pdf.map(|pdf| pdf.to_vec()).unwrap_or_default());
        SHOWN.with_borrow_mut(|shown| shown.push((title.to_string(), pages)));
        Ok(())
    }

    /// The PDF in the last panel.
    pub fn last_pdf() -> Vec<u8> {
        LAST.take()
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

    use doc_packer_core::preview::Pixels;
    use tempfile::TempDir;

    use super::*;
    use crate::preview::form::{Form, read_original};
    use crate::preview::test_pdf::{A4, blank_pdf, damaged_note_pdf, fixture, form_pdf, mixed_pdf};
    use doc_packer_core::preview::{BoxId, Value};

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

    /// Every page of the copy looks like the one the preview draws from `shown`.
    fn check_same_picture(dir: &TempDir, copy: &PrintCopy, shown: &Path) {
        // SAFETY: a plain read.
        let printed = unsafe { copy.document().dataRepresentation() }.unwrap();
        let printed = write(dir, "printed.pdf", printed.to_vec());
        let [printed, shown] = [&printed, shown].map(|path| PreviewFile::open(path).unwrap());
        assert_eq!(printed.page_sizes().len(), shown.page_sizes().len());
        for page in 0..shown.page_sizes().len() {
            let picture = shown.draw(page, 60, 0).unwrap();
            let same = difference(&printed.draw(page, 60, 0).unwrap(), &picture);
            assert!(same < 5.0, "page {page} differs by {same}");
            // The same check does notice a page that is upside down.
            let turned = difference(&printed.draw(page, 60, 2).unwrap(), &picture);
            assert!(turned > 10.0, "page {page} differs by only {turned}");
        }
    }

    /// The mean difference between two pictures' bytes, 0 to 255.
    fn difference(a: &Pixels, b: &Pixels) -> f64 {
        assert_eq!((a.width, a.height), (b.width, b.height));
        let bytes = a.bgra.iter().zip(&b.bgra);
        let sum: f64 = bytes.map(|(a, b)| f64::from(a.abs_diff(*b))).sum();
        sum / a.bgra.len() as f64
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
        let bytes = fs::read(fixture("corpus/v1/jordan/passport-photo.jpg")).unwrap();
        let (start, rest) = bytes.split_at(2);
        let upright = write(&dir, "a.jpg", &bytes);
        let turned = write(&dir, "b.jpg", [start, ON_ITS_SIDE, rest].concat());
        let sizes = [&upright, &turned].map(|path| {
            let copy = read(path).unwrap();
            // SAFETY: a plain read.
            assert_eq!(unsafe { copy.document().pageCount() }, 1);
            check_same_picture(&dir, &copy, path);
            boxes(&copy, 0)[0]
        });
        assert_ne!(sizes[0], sizes[1]);
    }

    #[test]
    fn mixed_pages_print_as_shown_even_if_the_file_changes_later() {
        let dir = TempDir::new().unwrap();
        let shown = write(&dir, "shown.pdf", mixed_pdf());
        let path = write(&dir, "a.pdf", mixed_pdf());
        let copy = read(&path).unwrap();
        fs::write(&path, blank_pdf(1, A4)).unwrap();

        // The last page is cropped, and stays so.
        assert_eq!(boxes(&copy, 3), [(300.2, 400.2), (595.2, 842.2)]);
        check_same_picture(&dir, &copy, &shown);
    }

    #[test]
    fn a_pdf_that_must_not_be_printed_says_so() {
        let path = fixture("protected-pdf/no-printing.pdf");
        assert_eq!(read(&path).err(), Some(PrintError::NotAllowed));
    }

    #[test]
    fn what_the_preview_refuses_is_not_printed_either() {
        let dir = TempDir::new().unwrap();
        // Following a link could lead out of the added folders.
        let link = dir.path().join("link.pdf");
        std::os::unix::fs::symlink(fixture("corpus/v1/jordan/passport.pdf"), &link).unwrap();
        let locked = fixture("protected-pdf/locked.pdf");
        let whole = fs::read(fixture("corpus/v1/jordan/IMG_0412.HEIC")).unwrap();
        let cut_short = write(&dir, "cut.heic", &whole[..whole.len() / 2]);
        let errors = [link, locked, cut_short].map(|path| read(&path).err());
        assert_eq!(errors, [Some(PrintError::CantPrint); 3]);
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

    /// macOS draws the print on its own thread, where this would close the app.
    #[test]
    fn a_pdf_with_a_note_that_cannot_be_drawn_is_refused() {
        let dir = TempDir::new().unwrap();
        let path = write(&dir, "a.pdf", damaged_note_pdf());
        assert_eq!(read(&path).err(), Some(PrintError::DamagedNote));
        // It does open here, so "check that it opens" would lead nowhere.
        assert!(!PrintError::DamagedNote.message().1.contains("opens"));
    }

    #[test]
    fn what_cannot_go_into_the_form_is_not_left_out_on_paper() {
        let dir = TempDir::new().unwrap();
        let path = write(&dir, "a.pdf", form_pdf());
        let file = FileVersion::look_up(&path).unwrap();
        let print = |index, value| {
            let mut form = Form::default();
            form.take_original(Ok(read_original(&file).unwrap()));
            form.fill_in(BoxId { page: 0, index }, value);
            PrintCopy::filled(&form.to_fill(&file).unwrap()).err()
        };
        let text = |text: &str| Value::Text(text.into());
        assert_eq!(print(0, text("Jordan")), None);
        assert_eq!(print(0, text("a\u{1}b")), Some(PrintError::TextRefused));
        assert_eq!(print(99, Value::Tick(true)), Some(PrintError::BoxRefused));
    }
}
