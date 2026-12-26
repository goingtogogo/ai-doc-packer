//! Draws the pages of PDFs and images into one new PDF in memory, with macOS PDFKit and
//! CoreGraphics. Every page looks as in its document; form boxes and notes become part of the
//! page, and links are lost. It never sees a path: the caller reads the user's files and writes
//! the result.
//!
//! No document's notes are ever changed: PDFKit would draw them again on a thread of its own,
//! where an exception closes the app.

use std::f64::consts::FRAC_PI_2;

use objc2::rc::Retained;
use objc2::{AnyThread as _, msg_send};
use objc2_core_foundation::{
    CFData, CFDictionary, CFMutableData, CFNumber, CFRetained, CFString, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGContext, CGDataConsumer, CGImage, CGPDFContextBeginPage, CGPDFContextClose,
    CGPDFContextCreate, CGPDFContextEndPage, kCGPDFContextMediaBox,
};
use objc2_foundation::{NSData, NSString};
use objc2_image_io::{CGImageDestination, CGImageSource, kCGImagePropertyOrientation};
use objc2_pdf_kit::{PDFAnnotation, PDFDisplayBox, PDFDocument, PDFPage};

use super::export::{ExportError, ExportSkip};
use crate::extract::FileKind;
use crate::preview::{
    guarded, has_unclear_tick, is_hidden, kind_of, notes, pdf_page_size, to_text,
};

mod compare;

/// A4 portrait in PDF points (1/72 inch).
const A4: CGSize = CGSize {
    width: 595.0,
    height: 842.0,
};

pub struct Merged {
    pub bytes: Vec<u8>,
    pub pages: usize,
    /// Position in the input and why it was left out.
    pub skipped: Vec<(usize, ExportSkip)>,
}

/// Every page of every document, in order. One that cannot be read, or that would look
/// different, is skipped whole.
pub fn merge(documents: &[(FileKind, Vec<u8>)]) -> Result<Merged, ExportError> {
    let mut opened = Vec::new();
    let mut skipped = Vec::new();
    for (index, (kind, bytes)) in documents.iter().enumerate() {
        match open(*kind, bytes) {
            Ok(document) => opened.push((index, document)),
            Err(reason) => skipped.push((index, reason)),
        }
    }
    // Again without the ones that failed, until all that are left come out right.
    while !opened.is_empty() {
        let failed = match draw_all(&opened)? {
            Drawn::Finished(bytes) => {
                let different = different_documents(&bytes, &opened)?;
                if different.is_empty() {
                    skipped.sort_by_key(|(index, _)| *index);
                    return Ok(Merged {
                        bytes,
                        pages: opened
                            .iter()
                            .map(|(_, document)| document.pages.len())
                            .sum(),
                        skipped,
                    });
                }
                different
            }
            Drawn::FailedAt(index) => vec![(index, ExportSkip::Unreadable)],
        };
        opened.retain(|(index, _)| !failed.iter().any(|(failed, _)| failed == index));
        skipped.extend(failed);
    }
    Err(ExportError::NothingToExport)
}

struct Opened {
    /// A page does not keep its document alive.
    _source: Option<Retained<PDFDocument>>,
    pages: Vec<Page>,
}

struct Page {
    content: Content,
    /// As the reader sees it, so after any turn.
    size: CGSize,
}

enum Content {
    Pdf(Retained<PDFPage>),
    /// An image and the quarter turns clockwise that put it upright.
    Image(CFRetained<CGImage>, u8),
}

enum Drawn {
    Finished(Vec<u8>),
    /// The position of a document that raised an exception.
    FailedAt(usize),
}

fn draw_all(documents: &[(usize, Opened)]) -> Result<Drawn, ExportError> {
    let data = CFMutableData::new(None, 0).ok_or(ExportError::MergeFailed)?;
    let consumer = CGDataConsumer::with_cf_data(Some(&data)).ok_or(ExportError::MergeFailed)?;
    // SAFETY: no page size, as each page brings its own, and no options.
    let context = unsafe { CGPDFContextCreate(Some(&consumer), std::ptr::null(), None) };
    let context = context.ok_or(ExportError::MergeFailed)?;
    for (index, document) in documents {
        for page in &document.pages {
            if guarded(|| draw_new_page(page, &context)).is_none() {
                return Ok(Drawn::FailedAt(*index));
            }
        }
    }
    CGPDFContextClose(Some(&context));
    Ok(Drawn::Finished(data.to_vec()))
}

fn draw_new_page(page: &Page, context: &CGContext) {
    let area = CGRect::new(CGPoint::new(0.0, 0.0), page.size);
    // SAFETY: a CGRect is four plain numbers, and CoreGraphics asks for its bytes.
    let bytes =
        unsafe { std::slice::from_raw_parts((&raw const area).cast::<u8>(), size_of::<CGRect>()) };
    let area = CFData::from_bytes(bytes);
    // SAFETY: reads an immutable CoreGraphics constant.
    let info = CFDictionary::from_slices(&[unsafe { kCGPDFContextMediaBox }], &[&*area]);
    // SAFETY: the dictionary holds the type CoreGraphics documents for that key.
    unsafe { CGPDFContextBeginPage(Some(context), Some(info.as_opaque())) };
    match &page.content {
        Content::Pdf(pdf_page) => draw_with_notes(pdf_page, context),
        Content::Image(image, turns) => draw_image(image, *turns, page.size, context),
    }
    CGPDFContextEndPage(Some(context));
}

/// The page with the notes and form boxes that show on screen. Drawn at once, PDFKit would
/// choose them as for printing: it leaves some out and adds others.
fn draw_with_notes(page: &PDFPage, context: &CGContext) {
    // SAFETY: plain PDFKit calls on the thread that opened the document. This hides the notes in
    // the drawing of the page only, and changes none of them.
    unsafe {
        page.setDisplaysAnnotations(false);
        page.drawWithBox_toContext(PDFDisplayBox::CropBox, context);
    }
    for note in shown_notes(page) {
        CGContext::save_g_state(Some(context));
        if is_signature(&note) {
            draw_signature(page, &note, context);
        } else {
            // SAFETY: as above.
            unsafe { note.drawWithBox_inContext(PDFDisplayBox::CropBox, context) };
        }
        CGContext::restore_g_state(Some(context));
    }
}

/// Without comment windows: they may be private, and printing leaves them out too.
fn shown_notes(page: &PDFPage) -> Vec<Retained<PDFAnnotation>> {
    let notes = notes(page);
    let notes = notes.iter().flat_map(|notes| notes.iter());
    // SAFETY: a plain read.
    notes
        .filter(
            |note| unsafe { note.shouldDisplay() } && !is_hidden(note) && !is_comment_window(note),
        )
        .collect()
}

fn is_comment_window(note: &PDFAnnotation) -> bool {
    kind_of(note).as_deref() == Some("/Popup")
}

fn is_signature(note: &PDFAnnotation) -> bool {
    // SAFETY: a plain read. Asked this way as most notes have no such kind, and the crate's own
    // method panics on that.
    let field: Option<Retained<NSString>> = unsafe { msg_send![note, widgetFieldType] };
    field.is_some_and(|field| to_text(&field) == "/Sig")
}

/// PDFKit leaves a signature out if its page is turned, or cropped far from its corner. So the
/// page gets a plain box for a moment, and the drawing is moved to its place here.
fn draw_signature(page: &PDFPage, note: &PDFAnnotation, context: &CGContext) {
    let (media, crop) = (PDFDisplayBox::MediaBox, PDFDisplayBox::CropBox);
    // SAFETY: plain PDFKit calls on the thread that opened the document, and only in memory.
    unsafe {
        let (old_media, old_crop) = (page.boundsForBox(media), page.boundsForBox(crop));
        let rotation = page.rotation();
        CGContext::concat_ctm(Some(context), page.transformForBox(crop));
        let bounds = note.bounds();
        let plain = CGSize::new(
            bounds.origin.x + bounds.size.width,
            bounds.origin.y + bounds.size.height,
        );
        let plain = CGRect::new(CGPoint::new(0.0, 0.0), plain);
        page.setRotation(0);
        page.setBounds_forBox(plain, media);
        page.setBounds_forBox(plain, crop);
        note.drawWithBox_inContext(crop, context);
        page.setBounds_forBox(old_media, media);
        page.setBounds_forBox(old_crop, crop);
        page.setRotation(rotation);
    }
}

/// The whole image, as large as fits on the page.
fn draw_image(image: &CGImage, turns: u8, page: CGSize, context: &CGContext) {
    // CoreGraphics turns around the bottom left corner, so the image is moved back first.
    let (x, y) = match turns {
        1 => (0.0, page.height),
        2 => (page.width, page.height),
        3 => (page.width, 0.0),
        _ => (0.0, 0.0),
    };
    CGContext::translate_ctm(Some(context), x, y);
    CGContext::rotate_ctm(Some(context), -FRAC_PI_2 * f64::from(turns));
    let room = if turns.is_multiple_of(2) {
        page
    } else {
        CGSize::new(page.height, page.width)
    };
    let width = CGImage::width(Some(image)) as f64;
    let height = CGImage::height(Some(image)) as f64;
    let scale = (room.width / width).min(room.height / height);
    let size = CGSize::new(width * scale, height * scale);
    let centred = CGPoint::new(
        (room.width - size.width) / 2.0,
        (room.height - size.height) / 2.0,
    );
    CGContext::draw_image(Some(context), CGRect::new(centred, size), Some(image));
}

/// The documents with a page that looks different in the finished PDF.
fn different_documents(
    finished: &[u8],
    documents: &[(usize, Opened)],
) -> Result<Vec<(usize, ExportSkip)>, ExportError> {
    let finished = open(FileKind::Pdf, finished).map_err(|_| ExportError::MergeFailed)?;
    let mut new_pages = finished.pages.iter();
    let mut different = Vec::new();
    for (index, document) in documents {
        let new: Vec<&Page> = new_pages.by_ref().take(document.pages.len()).collect();
        // A page that went missing must fail the export, never go unnoticed.
        if new.len() != document.pages.len() {
            return Err(ExportError::MergeFailed);
        }
        let mut pairs = document.pages.iter().zip(new);
        if !pairs.all(|(page, new)| compare::looks_the_same(page, new)) {
            different.push((*index, ExportSkip::LooksDifferent));
        }
    }
    Ok(different)
}

fn open(kind: FileKind, bytes: &[u8]) -> Result<Opened, ExportSkip> {
    let opened = guarded(|| match kind {
        FileKind::Pdf => open_pdf(bytes),
        FileKind::Png | FileKind::Jpeg => open_image(bytes).ok_or(ExportSkip::Unreadable),
        FileKind::Heic => convert_image(bytes, "public.jpeg")
            .and_then(|jpeg| open_image(&jpeg))
            .ok_or(ExportSkip::Unreadable),
    });
    opened.unwrap_or(Err(ExportSkip::Unreadable))
}

fn open_pdf(bytes: &[u8]) -> Result<Opened, ExportSkip> {
    let data = NSData::with_bytes(bytes);
    // SAFETY: plain PDFKit calls; page indexes are below the page count.
    let (document, pages) = unsafe {
        let document =
            PDFDocument::initWithData(PDFDocument::alloc(), &data).ok_or(ExportSkip::Unreadable)?;
        // A locked PDF opens, but its pages come out blank.
        if document.isLocked() {
            return Err(ExportSkip::Locked);
        }
        let pages: Option<Vec<Page>> = (0..document.pageCount())
            .map(|index| page_of(document.pageAtIndex(index)?))
            .collect();
        (document, pages)
    };
    let pages = pages.ok_or(ExportSkip::Unreadable)?;
    let pdf_pages: Vec<&PDFPage> = pages
        .iter()
        .filter_map(|page| match &page.content {
            Content::Pdf(pdf_page) => Some(&**pdf_page),
            Content::Image(..) => None,
        })
        .collect();
    match has_unclear_tick(&pdf_pages, bytes) {
        Some(false) if !pages.is_empty() => Ok(Opened {
            _source: Some(document),
            pages,
        }),
        Some(true) => Err(ExportSkip::UnclearTick),
        _ => Err(ExportSkip::Unreadable),
    }
}

/// `None` for a page without a size, which can't be drawn.
fn page_of(pdf_page: Retained<PDFPage>) -> Option<Page> {
    let size = pdf_page_size(&pdf_page);
    size.is_usable().then(|| Page {
        content: Content::Pdf(pdf_page),
        size: CGSize::new(size.width, size.height),
    })
}

/// One A4 page, on its side for a wide image.
fn open_image(bytes: &[u8]) -> Option<Opened> {
    let (image, orientation) = read_image(bytes)?;
    // Phones store a photo sideways with a note on how to turn it.
    let turns: u8 = match orientation {
        3 | 4 => 2,
        5 | 6 => 1,
        7 | 8 => 3,
        _ => 0,
    };
    let (width, height) = (CGImage::width(Some(&image)), CGImage::height(Some(&image)));
    if width == 0 || height == 0 {
        return None;
    }
    let is_wide = (width > height) == turns.is_multiple_of(2) && width != height;
    let size = if is_wide {
        CGSize::new(A4.height, A4.width)
    } else {
        A4
    };
    let content = Content::Image(image, turns);
    Some(Opened {
        _source: None,
        pages: vec![Page { content, size }],
    })
}

/// The image and its EXIF orientation (1 to 8; 1 is upright).
fn read_image(bytes: &[u8]) -> Option<(CFRetained<CGImage>, i32)> {
    let data = CFData::from_bytes(bytes);
    // SAFETY: valid arguments and no options dictionary; ImageIO documents the
    // orientation property as a CFNumber under a CFString key.
    unsafe {
        let source = CGImageSource::with_data(&data, None)?;
        let image = source.image_at_index(0, None)?;
        let orientation = source
            .properties_at_index(0, None)
            .and_then(|properties| {
                properties
                    .cast_unchecked::<CFString, CFNumber>()
                    .get(kCGImagePropertyOrientation)
            })
            .and_then(|number| number.as_i32())
            .unwrap_or(1);
        Some((image, orientation))
    }
}

/// The image in another format, e.g. "public.jpeg". For HEIC: PDF cannot hold it, and its
/// plain pixels would be many times larger than a JPEG.
pub(super) fn convert_image(bytes: &[u8], format: &str) -> Option<Vec<u8>> {
    let data = CFData::from_bytes(bytes);
    let converted = CFMutableData::new(None, 0)?;
    // SAFETY: valid arguments and no option dictionaries.
    let written = unsafe {
        let source = CGImageSource::with_data(&data, None)?;
        let kind = CFString::from_str(format);
        let destination = CGImageDestination::with_data(&converted, &kind, 1, None)?;
        // From the source, not the image, so the orientation comes along.
        destination.add_image_from_source(&source, 0, None);
        destination.finalize()
    };
    written.then(|| converted.to_vec())
}

#[cfg(test)]
mod form_tests;
#[cfg(test)]
mod tests;
