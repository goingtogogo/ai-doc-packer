//! Signatures on a page. PDFKit leaves them out of some turned or cropped pages, on screen and
//! on paper, though it draws every other note there.

use std::panic::AssertUnwindSafe;

use objc2::rc::Retained;
use objc2::{exception, msg_send};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGContext;
use objc2_foundation::NSString;
use objc2_pdf_kit::{PDFAnnotation, PDFDisplayBox, PDFPage};

use super::macos::{page_picture, pdf_page};
use super::{PreviewFile, guarded, is_hidden, kind_of, notes, pdf_page_size, to_text};

/// Wide enough that a thin line of a signature still leaves a mark.
const WIDTH: u32 = 600;

/// Without comment windows: they may be private, and printing leaves them out too.
pub(crate) fn shown_notes(page: &PDFPage) -> Vec<Retained<PDFAnnotation>> {
    let notes = notes(page);
    let notes = notes.iter().flat_map(|notes| notes.iter());
    // SAFETY: a plain read.
    notes
        .filter(
            |note| unsafe { note.shouldDisplay() } && !is_hidden(note) && !is_comment_window(note),
        )
        .collect()
}

pub(crate) fn is_comment_window(note: &PDFAnnotation) -> bool {
    kind_of(note).as_deref() == Some("/Popup")
}

pub(crate) fn is_signature(note: &PDFAnnotation) -> bool {
    // SAFETY: a plain read. Asked this way as most notes have no such kind, and the crate's own
    // method panics on that.
    let field: Option<Retained<NSString>> = unsafe { msg_send![note, widgetFieldType] };
    field.is_some_and(|field| to_text(&field) == "/Sig")
}

/// PDFKit leaves a signature out if its page is turned, or cropped far from its corner. So the
/// page gets a plain box for a moment, and the drawing is moved to its place here.
pub(crate) fn draw_signature(page: &PDFPage, note: &PDFAnnotation, context: &CGContext) {
    let (media, crop) = (PDFDisplayBox::MediaBox, PDFDisplayBox::CropBox);
    // SAFETY: plain PDFKit calls on the thread that opened the document, and only in memory.
    let drawn = unsafe {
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
        let draw = || note.drawWithBox_inContext(crop, context);
        let drawn = exception::catch(AssertUnwindSafe(draw));
        page.setBounds_forBox(old_media, media);
        page.setBounds_forBox(old_crop, crop);
        page.setRotation(rotation);
        drawn
    };
    // Only now, as the preview goes on using the page.
    if let Err(Some(raised)) = drawn {
        exception::throw(raised);
    }
}

/// Adds the signatures that are missing after PDFKit has drawn the page.
pub(super) fn draw_left_out(page: &PDFPage, context: &CGContext) {
    for note in shown_signatures(page) {
        if !has_ink(page, |context| draw_note(&note, context)) {
            CGContext::save_g_state(Some(context));
            draw_signature(page, &note, context);
            CGContext::restore_g_state(Some(context));
        }
    }
}

impl PreviewFile {
    /// Whether macOS would print a page without a signature that the preview shows, on portrait
    /// paper.
    pub fn loses_signature_on_paper(&self) -> bool {
        let Some(doc) = self.pdf() else { return false };
        (0..self.page_sizes().len()).any(|page| {
            let loses = guarded(|| pdf_page(doc, page).is_some_and(|p| page_loses_signature(&p)));
            loses == Some(true)
        })
    }
}

fn page_loses_signature(page: &PDFPage) -> bool {
    let signatures = shown_signatures(page);
    if signatures.is_empty() {
        return false;
    }
    let size = pdf_page_size(page);
    // macOS turns a wide page to fit the paper, and leaves every signature out unless the page
    // then lies as it is stored. Measured with real print jobs.
    let turned_to_fit = if size.width > size.height { 90 } else { 0 };
    // SAFETY: plain PDFKit calls on the thread that opened the document, and only in memory.
    let rotation = unsafe { page.rotation() };
    let is_as_stored = (rotation - turned_to_fit) % 360 == 0;
    // SAFETY: as above.
    unsafe { page.setRotation(0) };
    let is_lost = signatures.iter().any(|note| {
        // SAFETY: a plain read.
        let may_print = is_as_stored && unsafe { note.shouldPrint() };
        let is_printed = may_print && has_ink(page, |context| draw_note(note, context));
        // An empty box has nothing to lose.
        !is_printed && has_ink(page, |context| draw_signature(page, note, context))
    });
    // SAFETY: as above.
    unsafe { page.setRotation(rotation) };
    is_lost
}

fn shown_signatures(page: &PDFPage) -> Vec<Retained<PDFAnnotation>> {
    let mut notes = shown_notes(page);
    notes.retain(|note| is_signature(note));
    notes
}

pub(super) fn draw_note(note: &PDFAnnotation, context: &CGContext) {
    // SAFETY: a live context, on the thread that opened the document.
    unsafe { note.drawWithBox_inContext(PDFDisplayBox::CropBox, context) };
}

/// Whether `draw` leaves a mark on an empty page of this size.
fn has_ink(page: &PDFPage, draw: impl FnOnce(&CGContext)) -> bool {
    let picture = page_picture(page, WIDTH, 0, draw);
    picture.is_ok_and(|picture| picture.bgra.iter().any(|byte| *byte != u8::MAX))
}
