//! Joins PDFs and images into one PDF in memory, with macOS PDFKit and CoreGraphics.
//! It never sees a path: the caller reads the user's files and writes the result.

use std::collections::HashSet;

use objc2::AnyThread as _;
use objc2::rc::Retained;
use objc2_core_foundation::{
    CFData, CFMutableData, CFNumber, CFRetained, CFString, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGDataConsumer, CGImage, CGImageAlphaInfo,
    CGPDFContextBeginPage, CGPDFContextClose, CGPDFContextCreate, CGPDFContextEndPage,
};
use objc2_foundation::{NSData, NSString};
use objc2_image_io::{CGImageDestination, CGImageSource, kCGImagePropertyOrientation};
use objc2_pdf_kit::{PDFAnnotation, PDFDisplayBox, PDFDocument, PDFPage, PDFWidgetCellState};

use super::export::{ExportError, ExportSkip};
use crate::extract::FileKind;
use crate::preview::{guarded, is_ticked, notes, to_text, widgets};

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

/// Every page of every document, in order. One that cannot be read is skipped whole.
pub fn merge(documents: &[(FileKind, Vec<u8>)]) -> Result<Merged, ExportError> {
    let merged = join_and_save(documents, &[]);
    if !matches!(merged, Err(ExportError::MergeFailed)) {
        return merged;
    }
    // A damaged note that brings its own drawing passes `notes_can_be_drawn` and fails only the
    // save, on this thread. A form may lose a tick only next to another one. So the documents are
    // added one by one, to leave out the ones that do it.
    let mut damaged = Vec::new();
    for index in 0..documents.len() {
        let so_far = join_and_save(&documents[..=index], &damaged);
        if matches!(so_far, Err(ExportError::MergeFailed)) {
            damaged.push(index);
        }
    }
    join_and_save(documents, &damaged)
}

fn join_and_save(
    documents: &[(FileKind, Vec<u8>)],
    damaged: &[usize],
) -> Result<Merged, ExportError> {
    guarded(|| {
        let joined = join(documents, damaged)?;
        // SAFETY: plain PDFKit calls on the thread that made the document.
        let (pages, data) = unsafe {
            (
                joined.output.pageCount(),
                joined.output.dataRepresentation(),
            )
        };
        // A page PDFKit refused must fail the export, never go missing quietly.
        if pages != joined.pages {
            return Err(ExportError::MergeFailed);
        }
        let bytes = data.ok_or(ExportError::MergeFailed)?.to_vec();
        // Nor may an answer go missing quietly.
        if !joined.ticks.is_empty() && !has_ticks(&bytes, &joined.ticks) {
            return Err(ExportError::MergeFailed);
        }
        Ok(Merged {
            bytes,
            pages,
            skipped: joined.skipped,
        })
    })
    .unwrap_or(Err(ExportError::MergeFailed))
}

struct Joined {
    output: Retained<PDFDocument>,
    /// A page does not keep its document alive, so these stay as long as `output`.
    _sources: Vec<Retained<PDFDocument>>,
    pages: usize,
    /// Which form boxes are ticked, in page order.
    ticks: Vec<bool>,
    skipped: Vec<(usize, ExportSkip)>,
}

/// Joins all but the documents at the positions in `damaged`, which are reported as skipped.
fn join(documents: &[(FileKind, Vec<u8>)], damaged: &[usize]) -> Result<Joined, ExportError> {
    // SAFETY: a new document, used on this thread only.
    let output = unsafe { PDFDocument::new() };
    let mut sources = Vec::new();
    let mut skipped = Vec::new();
    let mut ticks = Vec::new();
    let mut field_names = HashSet::new();
    let mut count = 0;
    for (index, (kind, bytes)) in documents.iter().enumerate() {
        if damaged.contains(&index) {
            skipped.push((index, ExportSkip::Unreadable));
            continue;
        }
        let opened = match kind {
            FileKind::Pdf => open_pdf(bytes),
            FileKind::Png | FileKind::Jpeg => image_as_pdf(bytes),
            FileKind::Heic => convert_image(bytes, "public.jpeg")
                .ok_or(ExportSkip::Unreadable)
                .and_then(|jpeg| image_as_pdf(&jpeg)),
        };
        let opened = opened.and_then(|(source, pages)| {
            let boxes = form_boxes(&pages);
            guarded(|| rename_taken_fields(&boxes, &mut field_names))
                .ok_or(ExportSkip::Unreadable)?;
            Ok((source, pages, boxes))
        });
        match opened {
            Ok((source, pages, boxes)) => {
                let ticked: Vec<bool> = boxes.iter().map(|form_box| is_ticked(form_box)).collect();
                for page in &pages {
                    // SAFETY: `count` is the page count so far, so this appends.
                    unsafe { output.insertPage_atIndex(page, count) };
                    count += 1;
                }
                // The save goes by what `output` knows of each question, and it only learns that
                // when a box is set. Without this it loses every answer but the first one.
                for (form_box, _) in boxes.iter().zip(&ticked).filter(|(_, on)| **on) {
                    // SAFETY: a plain call on the thread that owns both documents.
                    unsafe { form_box.setButtonWidgetState(PDFWidgetCellState::OnState) };
                }
                ticks.extend(ticked);
                sources.push(source);
            }
            Err(reason) => skipped.push((index, reason)),
        }
    }
    if count == 0 {
        return Err(ExportError::NothingToExport);
    }
    Ok(Joined {
        output,
        _sources: sources,
        pages: count,
        ticks,
        skipped,
    })
}

type OpenedPdf = (Retained<PDFDocument>, Vec<Retained<PDFPage>>);
type FormBox = Retained<PDFAnnotation>;

fn open_pdf(bytes: &[u8]) -> Result<OpenedPdf, ExportSkip> {
    let (document, pages) = open_pages(bytes)?;
    if !notes_can_be_drawn(&pages) {
        return Err(ExportSkip::Unreadable);
    }
    Ok((document, pages))
}

fn open_pages(bytes: &[u8]) -> Result<OpenedPdf, ExportSkip> {
    let data = NSData::with_bytes(bytes);
    // SAFETY: plain PDFKit calls; page indexes are below the page count.
    unsafe {
        let document =
            PDFDocument::initWithData(PDFDocument::alloc(), &data).ok_or(ExportSkip::Unreadable)?;
        // A locked PDF opens, but its pages come out blank.
        if document.isLocked() {
            return Err(ExportSkip::Locked);
        }
        let pages: Option<Vec<_>> = (0..document.pageCount())
            .map(|index| document.pageAtIndex(index))
            .collect();
        match pages {
            Some(pages) if !pages.is_empty() => Ok((document, pages)),
            _ => Err(ExportSkip::Unreadable),
        }
    }
}

/// False if drawing a note raises an exception. Once a page is in another document, PDFKit draws
/// its notes again on a thread of its own, where nothing catches that and the app would close.
fn notes_can_be_drawn(pages: &[Retained<PDFPage>]) -> bool {
    let drawn = guarded(|| {
        let context = scratch_context()?;
        for page in pages {
            // One by one: drawing the page leaves out hidden notes, and PDFKit's thread does not.
            for note in notes(page).iter().flatten() {
                // SAFETY: a live context, on the thread that opened the document.
                unsafe { note.drawWithBox_inContext(PDFDisplayBox::MediaBox, &context) };
            }
        }
        Some(())
    });
    drawn.flatten().is_some()
}

/// Gives the form fields of a document new names if an earlier document has one of them. Fields
/// with one name are one field in a PDF, so one form's ticks would show up in the other.
fn rename_taken_fields(boxes: &[FormBox], taken: &mut HashSet<String>) {
    let mut names = HashSet::new();
    for form_box in boxes {
        // SAFETY: a plain read on the thread that opened the document.
        if let Some(name) = unsafe { form_box.fieldName() } {
            names.insert(to_text(&name));
        }
    }
    // One ending for the whole document, so boxes that share a field still do.
    let mut ending = String::new();
    let mut number = 2;
    while names
        .iter()
        .any(|name| taken.contains(&format!("{name}{ending}")))
    {
        ending = format!("-{number}");
        number += 1;
    }
    if !ending.is_empty() {
        for form_box in boxes {
            // SAFETY: as above, and the document is only in memory.
            unsafe {
                if let Some(name) = form_box.fieldName() {
                    let new_name = format!("{}{ending}", to_text(&name));
                    form_box.setFieldName(Some(&NSString::from_str(&new_name)));
                }
            }
        }
    }
    taken.extend(names.iter().map(|name| format!("{name}{ending}")));
}

/// Every form box of these pages, in page order.
fn form_boxes(pages: &[Retained<PDFPage>]) -> Vec<FormBox> {
    pages.iter().flat_map(|page| widgets(notes(page))).collect()
}

/// True if every box in `ticks` that was ticked still is in the finished `pdf`. More may be: in
/// some files only a box's look says it is ticked, and PDFKit counts that only after a save.
fn has_ticks(pdf: &[u8], ticks: &[bool]) -> bool {
    let Ok((_document, pages)) = open_pages(pdf) else {
        return false;
    };
    let boxes = form_boxes(&pages);
    let is_kept = |(form_box, was_on): (&FormBox, &bool)| !was_on || is_ticked(form_box);
    boxes.len() == ticks.len() && boxes.iter().zip(ticks).all(is_kept)
}

/// Something to draw on; the picture is thrown away.
fn scratch_context() -> Option<CFRetained<CGContext>> {
    let (side, bytes_per_pixel) = (64, 4);
    let rgb = CGColorSpace::new_device_rgb();
    // SAFETY: with no buffer of ours, CoreGraphics makes and frees its own.
    unsafe {
        CGBitmapContextCreate(
            std::ptr::null_mut(),
            side,
            side,
            8,
            side * bytes_per_pixel,
            rgb.as_deref(),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    }
}

/// A one-page A4 PDF with the whole image on it, as large as fits, turned upright.
fn image_as_pdf(bytes: &[u8]) -> Result<OpenedPdf, ExportSkip> {
    let (image, orientation) = read_image(bytes).ok_or(ExportSkip::Unreadable)?;
    let pdf = draw_on_a4(&image).ok_or(ExportSkip::Unreadable)?;
    let (document, pages) = open_pdf(&pdf)?;
    // Phones store a photo sideways with a note on how to turn it. Turning the page
    // instead of the pixels keeps the photo's own JPEG data.
    let degrees = match orientation {
        3 | 4 => 180,
        5 | 6 => 90,
        7 | 8 => 270,
        _ => 0,
    };
    for page in &pages {
        // SAFETY: a multiple of 90, as PDFKit asks.
        unsafe { page.setRotation(degrees) };
    }
    Ok((document, pages))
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

fn draw_on_a4(image: &CGImage) -> Option<Vec<u8>> {
    let width = CGImage::width(Some(image)) as f64;
    let height = CGImage::height(Some(image)) as f64;
    if width == 0.0 || height == 0.0 {
        return None;
    }
    let page = if width > height {
        CGSize::new(A4.height, A4.width)
    } else {
        A4
    };
    let scale = (page.width / width).min(page.height / height);
    let size = CGSize::new(width * scale, height * scale);
    let centred = CGPoint::new(
        (page.width - size.width) / 2.0,
        (page.height - size.height) / 2.0,
    );
    let media_box = CGRect::new(CGPoint::new(0.0, 0.0), page);

    let data = CFMutableData::new(None, 0)?;
    let consumer = CGDataConsumer::with_cf_data(Some(&data))?;
    // SAFETY: `media_box` outlives the call and there are no option dictionaries.
    let context = unsafe {
        let context = CGPDFContextCreate(Some(&consumer), &media_box, None)?;
        CGPDFContextBeginPage(Some(&context), None);
        context
    };
    CGContext::draw_image(Some(&context), CGRect::new(centred, size), Some(image));
    CGPDFContextEndPage(Some(&context));
    CGPDFContextClose(Some(&context));
    Some(data.to_vec())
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
