//! Photos and scans: each one becomes an A4 page, the right way up.

use std::f64::consts::FRAC_PI_2;

use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFMutableData, CFNumber, CFRetained, CFString, CFType,
    CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{CGContext, CGDataProvider, CGImage};
use objc2_image_io::{
    CGImageDestination, CGImageSource, CGImageSourceStatus, kCGImagePropertyOrientation,
    kCGImageSourceShouldCache,
};

use super::A4;
use crate::extract::FileKind;
use crate::preview::upright_image;

pub(super) struct Photo {
    /// The user's file, to compare the finished page with.
    source: CFRetained<CGImageSource>,
    /// What goes into the PDF. For HEIC a JPEG, otherwise the file itself.
    image: CFRetained<CGImage>,
    orientation: Orientation,
}

/// How a stored image must be turned to be upright, as its EXIF orientation says.
#[derive(Clone, Copy)]
struct Orientation {
    is_mirrored: bool,
    /// Quarter turns clockwise, after the mirroring.
    turns: u8,
}

impl Orientation {
    fn from_exif(orientation: i32) -> Orientation {
        let (is_mirrored, turns) = match orientation {
            2 => (true, 0),
            3 => (false, 2),
            4 => (true, 2),
            5 => (true, 3),
            6 => (false, 1),
            7 => (true, 1),
            8 => (false, 3),
            _ => (false, 0),
        };
        Orientation { is_mirrored, turns }
    }
}

/// The photo and the size of its page: A4, on its side for a wide image. `None` if the file is
/// damaged or cut short.
pub(super) fn open(kind: FileKind, bytes: Vec<u8>) -> Option<(Photo, CGSize)> {
    if !is_whole(kind, &bytes) {
        return None;
    }
    let source = source_of(&bytes)?;
    let stored = match kind {
        FileKind::Heic => source_of(&convert_image(&bytes, "public.jpeg")?)?,
        _ => source.clone(),
    };
    drop(bytes);
    // SAFETY: a plain read, with options of the types ImageIO documents.
    let image = unsafe { stored.image_at_index(0, Some(no_cache().as_opaque())) }?;
    let orientation = Orientation::from_exif(exif_orientation(&stored));
    let (width, height) = (CGImage::width(Some(&image)), CGImage::height(Some(&image)));
    if width == 0 || height == 0 {
        return None;
    }
    let is_wide = (width > height) == orientation.turns.is_multiple_of(2) && width != height;
    let size = if is_wide {
        CGSize::new(A4.height, A4.width)
    } else {
        A4
    };
    let photo = Photo {
        source,
        image,
        orientation,
    };
    Some((photo, size))
}

/// macOS fills up a cut image with grey or black and doesn't say so.
fn is_whole(kind: FileKind, bytes: &[u8]) -> bool {
    match kind {
        FileKind::Png => bytes.windows(4).any(|chunk| chunk == b"IEND"),
        FileKind::Jpeg => is_whole_jpeg(bytes) == Some(true),
        // Converting a cut HEIC fails.
        _ => true,
    }
}

/// Reads it as if more could follow, as only then ImageIO tells after decoding if any is missing.
fn is_whole_jpeg(bytes: &[u8]) -> Option<bool> {
    // SAFETY: valid arguments and no options.
    unsafe {
        let source = CGImageSource::new_incremental(None);
        source.update_data(&CFData::from_bytes(bytes), false);
        let image = source.image_at_index(0, None)?;
        CGDataProvider::data(CGImage::data_provider(Some(&image)).as_deref())?;
        Some(source.status_at_index(0) == CGImageSourceStatus::StatusComplete)
    }
}

/// So that ImageIO doesn't keep the pixels of every photo, about 50 MB each.
fn no_cache() -> CFRetained<CFDictionary<CFString, CFType>> {
    let no: &CFType = CFBoolean::new(false);
    // SAFETY: reads an immutable ImageIO constant.
    CFDictionary::from_slices(&[unsafe { kCGImageSourceShouldCache }], &[no])
}

fn source_of(bytes: &[u8]) -> Option<CFRetained<CGImageSource>> {
    // SAFETY: options of the types ImageIO documents.
    unsafe { CGImageSource::with_data(&CFData::from_bytes(bytes), Some(no_cache().as_opaque())) }
}

/// 1 to 8; 1 is upright.
fn exif_orientation(source: &CGImageSource) -> i32 {
    // SAFETY: no options; ImageIO documents this property as a CFNumber under a CFString key.
    let number = unsafe {
        source.properties_at_index(0, None).and_then(|properties| {
            properties
                .cast_unchecked::<CFString, CFNumber>()
                .get(kCGImagePropertyOrientation)
        })
    };
    number.and_then(|number| number.as_i32()).unwrap_or(1)
}

/// The whole photo, as large as fits on the page.
pub(super) fn draw(photo: &Photo, page: CGSize, context: &CGContext) {
    let Orientation { is_mirrored, turns } = photo.orientation;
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
    if is_mirrored {
        CGContext::translate_ctm(Some(context), room.width, 0.0);
        CGContext::scale_ctm(Some(context), -1.0, 1.0);
    }
    draw_centred(&photo.image, room, context);
}

/// The same page made from the user's file as the preview draws it, so that a mistake in
/// [`draw`] is noticed.
pub(super) fn draw_as_preview(photo: &Photo, page: CGSize, longest: u32, context: &CGContext) {
    if let Some(image) = upright_image(&photo.source, longest) {
        draw_centred(&image, page, context);
    }
}

fn draw_centred(image: &CGImage, room: CGSize, context: &CGContext) {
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

/// The image in another format, e.g. "public.jpeg". For HEIC: PDF cannot hold it, and its
/// plain pixels would be many times larger than a JPEG.
pub(crate) fn convert_image(bytes: &[u8], format: &str) -> Option<Vec<u8>> {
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
