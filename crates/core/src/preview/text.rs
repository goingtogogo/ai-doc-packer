//! The text and links on a PDF page, read with macOS's own PDFKit. Photos and scans have
//! none, and that is no error.

use objc2::msg_send;
use objc2::rc::{Retained, autoreleasepool};
use objc2_core_foundation::{CGPoint, CGRect};
use objc2_foundation::{NSRange, NSURL};
use objc2_pdf_kit::{
    PDFAction, PDFActionGoTo, PDFActionURL, PDFAnnotation, PDFDestination, PDFDisplayBox,
    PDFDocument, PDFPage, PDFSelection,
};
use regex::Regex;

use super::macos::{PreviewFile, pdf_page};
use super::{Area, Link, LinkTarget, PageText, Spot};

impl PreviewFile {
    /// The text from one spot on `page` (from 0) to another, or `None` if there is none.
    pub fn text_between(&self, page: usize, from: Spot, to: Spot) -> Option<PageText> {
        self.on_page(page, |page, frame| {
            // SAFETY: plain PDFKit reads on the thread that owns the document.
            let selection =
                unsafe { page.selectionFromPoint_toPoint(frame.to_page(from), frame.to_page(to)) };
            page_text(selection, page, frame)
        })?
    }

    /// The word at a spot, or `None` if there is no text there.
    pub fn word_at(&self, page: usize, spot: Spot) -> Option<PageText> {
        self.on_page(page, |page, frame| {
            // SAFETY: as above.
            let selection = unsafe { page.selectionForWordAtPoint(frame.to_page(spot)) };
            page_text(selection, page, frame)
        })?
    }

    /// Where `words` are on `page`: for each match, one area per line. Capital letters don't
    /// matter, and a line break counts as a space.
    pub fn find(&self, page: usize, words: &str) -> Vec<Vec<Area>> {
        let Some(pattern) = pattern(words) else {
            return Vec::new();
        };
        let matches = self.on_page(page, |page, frame| {
            // SAFETY: as above.
            let text = unsafe { page.string() }.map(|text| text.to_string());
            let ranges = utf16_ranges(&text.unwrap_or_default(), &pattern);
            let areas = |range| {
                // SAFETY: as above; the range is inside the page's own text.
                let selection = unsafe { page.selectionForRange(range) }?;
                Some(line_areas(&selection, page, frame)).filter(|areas| !areas.is_empty())
            };
            ranges.into_iter().filter_map(areas).collect()
        });
        matches.unwrap_or_default()
    }

    /// The links on `page` that the preview may follow. Any other kind (a file, an app, a
    /// script) is left out, so it does nothing.
    pub fn links(&self, page: usize) -> Vec<Link> {
        let links = self.on_page(page, |page, frame| {
            // SAFETY: as above.
            let annotations = unsafe { page.annotations() };
            let link = |annotation: Retained<PDFAnnotation>| {
                // SAFETY: as above.
                let (kind, action, bounds) = unsafe {
                    (
                        annotation.r#type()?,
                        annotation.action()?,
                        annotation.bounds(),
                    )
                };
                if kind.to_string() != "Link" {
                    return None;
                }
                Some(Link {
                    area: frame.to_area(bounds),
                    target: target(&action, page)?,
                })
            };
            annotations.iter().filter_map(link).collect()
        });
        links.unwrap_or_default()
    }

    /// Runs `read` on a page of a PDF; `None` for an image or a page that isn't there.
    fn on_page<T>(&self, page: usize, read: impl FnOnce(&PDFPage, &Frame) -> T) -> Option<T> {
        autoreleasepool(|_| {
            let page = pdf_page(self.pdf()?, page)?;
            let frame = Frame::of(&page)?;
            Some(read(&page, &frame))
        })
    }
}

/// Changes places on the page as the reader sees it into PDFKit's own points, which start at
/// the bottom left of the page before its own rotation.
struct Frame {
    crop: CGRect,
    /// The page's own quarter turns clockwise.
    turns: u8,
}

impl Frame {
    fn of(page: &PDFPage) -> Option<Frame> {
        // SAFETY: plain reads.
        let (crop, rotation) =
            unsafe { (page.boundsForBox(PDFDisplayBox::CropBox), page.rotation()) };
        let usable = crop.size.width > 0.0 && crop.size.height > 0.0;
        usable.then(|| Frame {
            crop,
            turns: (rotation / 90).rem_euclid(4) as u8,
        })
    }

    fn to_page(&self, spot: Spot) -> CGPoint {
        let spot = spot.turned(4 - self.turns);
        CGPoint::new(
            self.crop.origin.x + spot.x * self.crop.size.width,
            self.crop.origin.y + (1.0 - spot.y) * self.crop.size.height,
        )
    }

    fn to_area(&self, rect: CGRect) -> Area {
        let (width, height) = (self.crop.size.width, self.crop.size.height);
        let top = self.crop.origin.y + height - rect.origin.y - rect.size.height;
        let area = Area {
            left: (rect.origin.x - self.crop.origin.x) / width,
            top: top / height,
            width: rect.size.width / width,
            height: rect.size.height / height,
        };
        area.turned(self.turns)
    }
}

fn page_text(
    selection: Option<Retained<PDFSelection>>,
    page: &PDFPage,
    frame: &Frame,
) -> Option<PageText> {
    let selection = selection?;
    // SAFETY: a plain read.
    let text = unsafe { selection.string() }?.to_string();
    let areas = line_areas(&selection, page, frame);
    (!text.trim().is_empty() && !areas.is_empty()).then_some(PageText { text, areas })
}

fn line_areas(selection: &PDFSelection, page: &PDFPage, frame: &Frame) -> Vec<Area> {
    // SAFETY: plain reads; the selection was made on this page.
    let lines = unsafe { selection.selectionsByLine() };
    let areas = lines.iter().map(|line| {
        let bounds = unsafe { line.boundsForPage(page) };
        frame.to_area(bounds)
    });
    areas.filter(|area| area.width > 0.0).collect()
}

/// `None` if there is nothing to look for.
pub(super) fn pattern(words: &str) -> Option<Regex> {
    let words: Vec<String> = words.split_whitespace().map(regex::escape).collect();
    if words.is_empty() {
        return None;
    }
    Regex::new(&format!("(?i){}", words.join(r"\s+"))).ok()
}

/// The matches as PDFKit counts letters: in UTF-16 units, not bytes.
pub(super) fn utf16_ranges(text: &str, pattern: &Regex) -> Vec<NSRange> {
    let mut ranges = Vec::new();
    let (mut bytes, mut units) = (0, 0);
    for found in pattern.find_iter(text) {
        units += text[bytes..found.start()].encode_utf16().count();
        let length = found.as_str().encode_utf16().count();
        ranges.push(NSRange::new(units, length));
        units += length;
        bytes = found.end();
    }
    ranges
}

fn target(action: &PDFAction, page: &PDFPage) -> Option<LinkTarget> {
    if let Some(action) = action.downcast_ref::<PDFActionURL>() {
        // SAFETY: a plain read.
        let url = unsafe { action.URL() }?;
        return Some(LinkTarget::Address(web_or_email(&url)?));
    }
    let action = action.downcast_ref::<PDFActionGoTo>()?;
    // SAFETY: the types are PDFKit's own. It is asked this way as a damaged link has no
    // destination, and the crate's own method panics on that.
    let destination: Option<Retained<PDFDestination>> = unsafe { msg_send![action, destination] };
    // SAFETY: plain reads.
    let (document, to) = unsafe { (page.document()?, destination?.page()?) };
    Some(LinkTarget::Page(page_number(&document, &to)?))
}

fn page_number(document: &PDFDocument, page: &PDFPage) -> Option<usize> {
    // SAFETY: plain reads. A page of another document gives a number past the end.
    let (number, count) = unsafe { (document.indexForPage(page), document.pageCount()) };
    (number < count).then_some(number)
}

fn web_or_email(url: &NSURL) -> Option<String> {
    let scheme = url.scheme()?.to_string().to_lowercase();
    let allowed = ["http", "https", "mailto"].contains(&scheme.as_str());
    allowed.then(|| url.absoluteString().map(|address| address.to_string()))?
}
