//! Drawing with macOS's own PDFKit and ImageIO.

use std::path::Path;

use objc2::AnyThread as _;
use objc2::rc::{Retained, autoreleasepool};
use objc2_core_foundation::{
    CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, CFURL, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGDataProvider, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo, CGInterpolationQuality, kCGColorSpaceSRGB,
};
use objc2_foundation::NSURL;
use objc2_image_io::{
    CGImageSource, kCGImagePropertyOrientation, kCGImagePropertyPixelHeight,
    kCGImagePropertyPixelWidth, kCGImageSourceCreateThumbnailFromImageAlways,
    kCGImageSourceCreateThumbnailWithTransform, kCGImageSourceShouldCache,
    kCGImageSourceThumbnailMaxPixelSize,
};
use objc2_pdf_kit::{PDFDisplayBox, PDFDocument, PDFPage};

use super::{PageSize, Pixels, PreviewError, check_readable, size_in_pixels};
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
        // Our threads have no pool of their own, so without one PDFKit's temporaries leak.
        autoreleasepool(|_| match FileKind::of(path) {
            Some(FileKind::Pdf) => open_pdf(path),
            Some(FileKind::Png | FileKind::Jpeg | FileKind::Heic) => open_image(path),
            None => Err(PreviewError::CantShow),
        })
        .map(PreviewFile)
    }

    /// Every page's size, first page first. An image is one page.
    pub fn page_sizes(&self) -> Vec<PageSize> {
        autoreleasepool(|_| match &self.0 {
            // SAFETY: plain PDFKit reads on the thread that owns the document.
            Kind::Pdf(doc) => (0..unsafe { doc.pageCount() })
                .filter_map(|page| unsafe { doc.pageAtIndex(page) })
                .map(|page| pdf_page_size(&page))
                .collect(),
            Kind::Image(_, size) => vec![*size],
        })
    }

    /// Draws `page` (from 0) `width_px` wide, on white. An image is never drawn larger than
    /// it is.
    pub fn draw(&self, page: usize, width_px: u32) -> Result<Pixels, PreviewError> {
        autoreleasepool(|_| match &self.0 {
            Kind::Pdf(doc) => draw_pdf_page(doc, page, width_px),
            Kind::Image(source, size) if page == 0 => draw_image(source, *size, width_px),
            Kind::Image(..) => Err(PreviewError::CantShow),
        })
    }
}

fn open_pdf(path: &Path) -> Result<Kind, PreviewError> {
    let url = NSURL::from_file_path(path).ok_or(PreviewError::CantShow)?;
    // SAFETY: a valid file URL; PDFKit returns nothing for a file it can't read.
    let doc = unsafe { PDFDocument::initWithURL(PDFDocument::alloc(), &url) }
        .ok_or(PreviewError::CantShow)?;
    // SAFETY: plain reads. A locked PDF opens but draws blank pages, so ask first.
    if unsafe { doc.isLocked() } {
        return Err(PreviewError::Locked);
    }
    Ok(Kind::Pdf(doc))
}

fn pdf_page_size(page: &PDFPage) -> PageSize {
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
    if on_its_side {
        PageSize {
            width: height,
            height: width,
        }
    } else {
        PageSize { width, height }
    }
}

fn draw_pdf_page(doc: &PDFDocument, page: usize, width_px: u32) -> Result<Pixels, PreviewError> {
    // SAFETY: PDFKit returns nothing for a page past the end.
    let page = unsafe { doc.pageAtIndex(page) }.ok_or(PreviewError::CantShow)?;
    let size = pdf_page_size(&page);
    let (width, height) = size_in_pixels(size, width_px)?;
    draw_on_white(width, height, |context| {
        CGContext::scale_ctm(
            Some(context),
            f64::from(width) / size.width,
            f64::from(height) / size.height,
        );
        // SAFETY: a live context. PDFKit applies the page's rotation and crop box, and
        // draws form fields and notes, which CGPDFDocument leaves out.
        unsafe { page.drawWithBox_toContext(PDFDisplayBox::CropBox, context) };
    })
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
) -> Result<Pixels, PreviewError> {
    let (width, height) = size_in_pixels(size, width_px.min(size.width as u32))?;
    let longest = CFNumber::new_i32(width.max(height) as i32);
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
    // Decodes straight to this size and turns a phone photo the right way up.
    // SAFETY: the options hold the types ImageIO documents for those keys.
    let image = unsafe { source.thumbnail_at_index(0, Some(options.as_opaque())) }
        .ok_or(PreviewError::CantShow)?;
    // A damaged HEIC gives an image with no pixels, and drawing it would leave a blank page.
    let provider = CGImage::data_provider(Some(&image));
    if CGDataProvider::data(provider.as_deref()).is_none() {
        return Err(PreviewError::CantShow);
    }
    draw_on_white(width, height, |context| {
        CGContext::draw_image(Some(context), whole(width, height), Some(&image));
    })
}

/// Runs `draw` on a white bitmap and returns its pixels. White, as pages and PNGs can be
/// see-through.
fn draw_on_white(
    width: u32,
    height: u32,
    draw: impl FnOnce(&CGContext),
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
    draw(&context);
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
