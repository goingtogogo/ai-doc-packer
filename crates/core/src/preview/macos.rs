//! Drawing with macOS's own PDFKit and ImageIO.

use std::f64::consts::FRAC_PI_2;
use std::panic::AssertUnwindSafe;
use std::path::Path;

use objc2::rc::{Retained, autoreleasepool};
use objc2::{AnyThread as _, msg_send};
use objc2_core_foundation::{
    CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, CFURL, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGDataProvider, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo, CGInterpolationQuality, kCGColorSpaceSRGB,
};
use objc2_foundation::{NSArray, NSData, NSURL};
use objc2_image_io::{
    CGImageSource, kCGImagePropertyOrientation, kCGImagePropertyPixelHeight,
    kCGImagePropertyPixelWidth, kCGImageSourceCreateThumbnailFromImageAlways,
    kCGImageSourceCreateThumbnailWithTransform, kCGImageSourceShouldCache,
    kCGImageSourceThumbnailMaxPixelSize,
};
use objc2_pdf_kit::{PDFAnnotation, PDFDisplayBox, PDFDocument, PDFPage};

use super::signatures::{draw_left_out, draw_note};
use super::{FALLBACK_SIZE, PageSize, Pixels, PreviewError, check_readable, size_in_pixels};
use crate::extract::FileKind;

/// An open file. It stays on the thread that opened it: a PDFKit document must not be shared.
pub struct PreviewFile(Kind);

enum Kind {
    Pdf(Retained<PDFDocument>),
    Image(CFRetained<CGImageSource>, PageSize),
}

impl PreviewFile {
    pub fn open(path: &Path) -> Result<PreviewFile, PreviewError> {
        check_readable(path)?;
        let opened = guarded(|| match FileKind::of(path) {
            Some(FileKind::Pdf) => open_pdf(path),
            Some(FileKind::Png | FileKind::Jpeg | FileKind::Heic) => open_image(path),
            None => Err(PreviewError::CantShow),
        });
        opened
            .unwrap_or(Err(PreviewError::CantShow))
            .map(PreviewFile)
    }

    /// A PDF already in memory, such as a filled form.
    pub fn from_pdf(bytes: &[u8]) -> Result<PreviewFile, PreviewError> {
        let opened = guarded(|| {
            // SAFETY: plain data; PDFKit returns nothing if it can't read it.
            let doc = unsafe {
                PDFDocument::initWithData(PDFDocument::alloc(), &NSData::with_bytes(bytes))
            };
            unlocked(doc)
        });
        opened
            .unwrap_or(Err(PreviewError::CantShow))
            .map(PreviewFile)
    }

    /// Every page's size, first page first; never one fewer than the file has. An image is
    /// one page.
    pub fn page_sizes(&self) -> Vec<PageSize> {
        let sizes = guarded(|| match &self.0 {
            // SAFETY: plain PDFKit reads on the thread that owns the document.
            Kind::Pdf(doc) => (0..unsafe { doc.pageCount() })
                .map(|page| {
                    unsafe { doc.pageAtIndex(page) }
                        .map(|page| pdf_page_size(&page))
                        .filter(|size| size.is_usable())
                        .unwrap_or(FALLBACK_SIZE)
                })
                .collect(),
            Kind::Image(_, size) => vec![*size],
        });
        sizes.unwrap_or_default()
    }

    /// Draws `page` (from 0) on white, turned clockwise by `turns` quarters and then
    /// `width_px` wide. An image is never drawn larger than it is.
    pub fn draw(&self, page: usize, width_px: u32, turns: u8) -> Result<Pixels, PreviewError> {
        let drawn = guarded(|| match &self.0 {
            Kind::Pdf(doc) => {
                let page = pdf_page(doc, page).ok_or(PreviewError::CantShow)?;
                page_picture(&page, width_px, turns, |context| {
                    draw_by_pdfkit(&page, context);
                    draw_left_out(&page, context);
                })
            }
            Kind::Image(source, size) if page == 0 => draw_image(source, *size, width_px, turns),
            Kind::Image(..) => Err(PreviewError::CantShow),
        });
        drawn.unwrap_or(Err(PreviewError::CantShow))
    }

    /// False if drawing a note raises an exception. macOS prints on a thread of its own, where
    /// nothing catches it and the app would close. Hidden and print-only notes count too.
    pub fn can_draw_notes(&self) -> bool {
        let Some(doc) = self.pdf() else { return true };
        (0..self.page_sizes().len()).all(|page| {
            // `None` if reading them raises an exception too.
            let notes = guarded(|| pdf_page(doc, page).and_then(|page| notes(&page)));
            if matches!(&notes, Some(Some(notes)) if notes.is_empty()) {
                return true;
            }
            // A page that just can't be read is no danger, so the others can still be printed.
            let draw = || {
                let page = pdf_page(doc, page)?;
                page_picture(&page, 50, 0, |context| draw_by_pdfkit(&page, context)).ok()
            };
            let draws_page = guarded(draw).is_some();
            let mut notes = notes.iter().flatten().flat_map(|notes| notes.iter());
            draws_page
                && notes.all(|note| {
                    let draw =
                        || draw_on_white((50, 50), 0, |context, _| draw_note(&note, context));
                    guarded(draw).is_some()
                })
        })
    }

    pub(super) fn pdf(&self) -> Option<&PDFDocument> {
        match &self.0 {
            Kind::Pdf(doc) => Some(doc),
            Kind::Image(..) => None,
        }
    }
}

/// Runs PDFKit code; `None` if it raised an Objective-C exception, as it does for some damaged
/// notes. Rust can't catch those by itself, so the whole app would close.
pub fn guarded<T>(run: impl FnOnce() -> T) -> Option<T> {
    // Our threads have no pool of their own, so without one PDFKit's temporaries leak.
    autoreleasepool(|_| objc2::exception::catch(AssertUnwindSafe(run)).ok())
}

fn open_pdf(path: &Path) -> Result<Kind, PreviewError> {
    let url = NSURL::from_file_path(path).ok_or(PreviewError::CantShow)?;
    // SAFETY: a valid file URL; PDFKit returns nothing for a file it can't read.
    unlocked(unsafe { PDFDocument::initWithURL(PDFDocument::alloc(), &url) })
}

fn unlocked(doc: Option<Retained<PDFDocument>>) -> Result<Kind, PreviewError> {
    let doc = doc.ok_or(PreviewError::CantShow)?;
    // SAFETY: plain reads. A locked PDF opens but draws blank pages, so ask first.
    if unsafe { doc.isLocked() } {
        return Err(PreviewError::Locked);
    }
    Ok(Kind::Pdf(doc))
}

pub(super) fn pdf_page(doc: &PDFDocument, page: usize) -> Option<Retained<PDFPage>> {
    // SAFETY: a plain read. PDFKit may raise an exception for a page past the end.
    if page >= unsafe { doc.pageCount() } {
        return None;
    }
    // SAFETY: the page is inside the document.
    unsafe { doc.pageAtIndex(page) }
}

/// A page's notes, form boxes and links. Asked this way as a damaged page has no list at all,
/// and the crate's own method panics on that.
pub(crate) fn notes(page: &PDFPage) -> Option<Retained<NSArray<PDFAnnotation>>> {
    // SAFETY: a plain read, and the type is PDFKit's own.
    unsafe { msg_send![page, annotations] }
}

pub(crate) fn pdf_page_size(page: &PDFPage) -> PageSize {
    // SAFETY: plain reads. The crop box is what a viewer shows.
    let (bounds, rotation) =
        unsafe { (page.boundsForBox(PDFDisplayBox::CropBox), page.rotation()) };
    upright(
        bounds.size.width,
        bounds.size.height,
        rotation % 180 != 0, // a quarter turn, either way
    )
}

fn upright(width: f64, height: f64, on_its_side: bool) -> PageSize {
    PageSize { width, height }.turned(on_its_side.into())
}

/// What `draw` draws on an empty page, in points from the page's bottom left corner.
pub(super) fn page_picture(
    page: &PDFPage,
    width_px: u32,
    turns: u8,
    draw: impl FnOnce(&CGContext),
) -> Result<Pixels, PreviewError> {
    let size = pdf_page_size(page);
    let turned = size_in_pixels(size.turned(turns), width_px)?;
    draw_on_white(turned, turns, |context, area| {
        CGContext::scale_ctm(
            Some(context),
            area.size.width / size.width,
            area.size.height / size.height,
        );
        draw(context);
    })
}

fn draw_by_pdfkit(page: &PDFPage, context: &CGContext) {
    // SAFETY: a live context. PDFKit applies the page's rotation and crop box, and
    // draws form fields and notes, which CGPDFDocument leaves out.
    unsafe { page.drawWithBox_toContext(PDFDisplayBox::CropBox, context) };
}

fn open_image(path: &Path) -> Result<Kind, PreviewError> {
    let url = CFURL::from_file_path(path).ok_or(PreviewError::CantShow)?;
    // SAFETY: reads an immutable ImageIO constant.
    let should_cache = unsafe { kCGImageSourceShouldCache };
    let no: &CFType = CFBoolean::new(false);
    // Our cache keeps the small picture; ImageIO need not keep the full-size one too.
    let options = CFDictionary::from_slices(&[should_cache], &[no]);
    // SAFETY: the options hold the type ImageIO documents for that key.
    let source = unsafe { CGImageSource::with_url(&url, Some(options.as_opaque())) }
        .ok_or(PreviewError::CantShow)?;
    let size = image_size(&source).ok_or(PreviewError::CantShow)?;
    Ok(Kind::Image(source, size))
}

fn image_size(source: &CGImageSource) -> Option<PageSize> {
    // SAFETY: ImageIO documents the properties as a dictionary with string keys, and the
    // keys are constants it defines.
    let (properties, width, height, orientation) = unsafe {
        (
            source.properties_at_index(0, None)?,
            kCGImagePropertyPixelWidth,
            kCGImagePropertyPixelHeight,
            kCGImagePropertyOrientation,
        )
    };
    let properties = unsafe { properties.cast_unchecked::<CFString, CFType>() };
    let number = |key: &CFString| properties.get(key)?.downcast_ref::<CFNumber>()?.as_f64();
    // EXIF orientations 5 to 8 are the ones that lie on their side.
    let on_its_side = number(orientation).is_some_and(|value| value >= 5.0);
    Some(upright(number(width)?, number(height)?, on_its_side))
}

fn draw_image(
    source: &CGImageSource,
    size: PageSize,
    width_px: u32,
    turns: u8,
) -> Result<Pixels, PreviewError> {
    let turned = size.turned(turns);
    let (width, height) = size_in_pixels(turned, width_px.min(turned.width as u32))?;
    let image = upright_image(source, width.max(height)).ok_or(PreviewError::CantShow)?;
    // A damaged HEIC gives an image with no pixels, and drawing it would leave a blank page.
    let provider = CGImage::data_provider(Some(&image));
    if CGDataProvider::data(provider.as_deref()).is_none() {
        return Err(PreviewError::CantShow);
    }
    draw_on_white((width, height), turns, |context, area| {
        CGContext::draw_image(Some(context), area, Some(&image));
    })
}

/// Decodes straight to this size and turns a phone photo the right way up.
pub(crate) fn upright_image(source: &CGImageSource, longest: u32) -> Option<CFRetained<CGImage>> {
    let longest = CFNumber::new_i32(longest as i32);
    let yes = CFBoolean::new(true);
    // SAFETY: reads immutable ImageIO constants.
    let keys = unsafe {
        [
            kCGImageSourceCreateThumbnailFromImageAlways,
            kCGImageSourceCreateThumbnailWithTransform,
            kCGImageSourceThumbnailMaxPixelSize,
        ]
    };
    let values: [&CFType; 3] = [yes, yes, &longest];
    let options = CFDictionary::from_slices(&keys, &values);
    // SAFETY: the options hold the types ImageIO documents for those keys.
    unsafe { source.thumbnail_at_index(0, Some(options.as_opaque())) }
}

/// Runs `draw` on a white bitmap of this size and returns its pixels. White, as pages and
/// PNGs can be see-through. `draw` gets the area to fill, and what it draws comes out turned.
pub(crate) fn draw_on_white(
    (width, height): (u32, u32),
    turns: u8,
    draw: impl FnOnce(&CGContext, CGRect),
) -> Result<Pixels, PreviewError> {
    let row_bytes = width as usize * 4;
    let mut bgra = vec![0u8; row_bytes * height as usize];
    // SAFETY: reads an immutable CoreGraphics constant.
    let srgb = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }));
    // SAFETY: `bgra` holds exactly `height` rows of `row_bytes` and outlives the context,
    // which is dropped before `bgra` is read.
    let context = unsafe {
        CGBitmapContextCreate(
            bgra.as_mut_ptr().cast(),
            width as usize,
            height as usize,
            8,
            row_bytes,
            srgb.as_deref(),
            CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0,
        )
    }
    .ok_or(PreviewError::CantShow)?;
    CGContext::set_rgb_fill_color(Some(&context), 1.0, 1.0, 1.0, 1.0);
    CGContext::fill_rect(Some(&context), whole(width, height));
    CGContext::set_interpolation_quality(Some(&context), CGInterpolationQuality::High);
    draw(&context, turn(&context, width, height, turns));
    drop(context);
    Ok(Pixels {
        width,
        height,
        bgra,
    })
}

fn whole(width: u32, height: u32) -> CGRect {
    CGRect::new(
        CGPoint::new(0.0, 0.0),
        CGSize::new(f64::from(width), f64::from(height)),
    )
}

/// Turns everything drawn from now on clockwise by `turns` quarters, and returns the area
/// that then covers the bitmap.
fn turn(context: &CGContext, width: u32, height: u32, turns: u8) -> CGRect {
    let (wide, high) = (f64::from(width), f64::from(height));
    // CoreGraphics counts from the bottom left and turns around that corner, so the turned
    // page is first moved back into the bitmap.
    let (x, y) = match turns % 4 {
        1 => (0.0, high),
        2 => (wide, high),
        3 => (wide, 0.0),
        _ => (0.0, 0.0),
    };
    CGContext::translate_ctm(Some(context), x, y);
    CGContext::rotate_ctm(Some(context), -FRAC_PI_2 * f64::from(turns % 4));
    if turns.is_multiple_of(2) {
        whole(width, height)
    } else {
        whole(height, width)
    }
}
