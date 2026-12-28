//! Compares pictures of a page before and after the export, as nobody may send a page that lost
//! an answer or a signature without knowing.
//!
//! The two are never equal to the pixel: thin lines come out a little darker or lighter, and
//! PDFKit draws the frames of some notes up to a point further out on screen. The limits below
//! were measured on Apple's own PDFs, the fixtures and generated forms.
//!
//! It can miss a note that shows almost nothing, such as a hairline circle or a lone full stop in
//! small print. It does not look at links, their frames or the page right under them.

use objc2_core_foundation::CGSize;
use objc2_core_graphics::CGContext;
use objc2_pdf_kit::{PDFAnnotation, PDFDisplayBox, PDFPage};

use super::{
    Content, Page, draw_signature, draw_with_notes, image, is_comment_window, is_signature,
    shown_notes,
};
use crate::preview::{
    Area, PageSize, Pixels, area_on_page, draw_on_white, guarded, is_choice, kind_of, notes,
    size_in_pixels,
};

const WIDTH: u32 = 1000;
/// Each pixel becomes the average of a square this wide, which evens out thin lines.
const BLUR: usize = 5;
/// A line may be this many pixels off.
const REACH: usize = 3;
/// Of 255. Lines differ by up to 26, and see-through colours by up to 38.
const LIMIT: u8 = 45;
/// Of 255, for the lines of a note itself.
const NOISE: u8 = 16;
/// Added up over a note, less than a lost "-" in small print.
const SPECK: u32 = 200;
/// How far around a note its frame may reach, in pixels.
const FRAME: usize = 6;
/// How far inside that a thick frame ends, in pixels.
const INSIDE: usize = 14;

/// Also false if one of them can't be drawn.
pub(super) fn looks_the_same(page: &Page, new: &Page) -> bool {
    guarded(|| compare(page, new)).flatten() == Some(true)
}

fn compare(page: &Page, new: &Page) -> Option<bool> {
    let Content::Pdf(new_page) = &new.content else {
        return None;
    };
    let after = pixels(new.size, |context| draw_plain(new_page, context))?;
    let (pdf_page, notes) = match &page.content {
        Content::Photo(photo) => {
            let longest = size_in_pixels(page_size(page.size), WIDTH).ok()?;
            let longest = longest.0.max(longest.1);
            let before = pixels(page.size, |context| {
                image::draw_as_preview(photo, page.size, longest, context);
            })?;
            let is_near = || Picture::of(&before).is_near(&Picture::of(&after), &[]);
            return Some(before == after || is_near());
        }
        Content::Pdf(pdf_page) => (pdf_page, shown_notes(pdf_page)),
    };
    // As the preview draws it, not as the export does, so that a mistake there is noticed.
    let before = pixels(page.size, |context| {
        // PDFKit can't leave out an open comment, so only here the export's own way is used.
        if has_open_comment(pdf_page) {
            return draw_with_notes(pdf_page, context);
        }
        // SAFETY: a plain call on the thread that opened the document.
        unsafe { pdf_page.setDisplaysAnnotations(true) };
        draw_plain(pdf_page, context);
        for note in notes.iter().filter(|note| is_signature(note)) {
            CGContext::save_g_state(Some(context));
            draw_signature(pdf_page, note, context);
            CGContext::restore_g_state(Some(context));
        }
    })?;
    // Often true, and much faster than the rest.
    if before == after {
        return Some(true);
    }
    let (before, after) = (Picture::of(&before), Picture::of(&after));
    let squares: Vec<(Square, Square)> = notes
        .iter()
        .filter_map(|note| {
            let square = before.square_of(note, pdf_page)?;
            Some((square, square.that_matters(note)))
        })
        .collect();
    let around: Vec<Square> = squares.iter().map(|(square, _)| *square).collect();
    if !before.is_near(&after, &around) {
        return Some(false);
    }
    if squares.is_empty() {
        return Some(true);
    }
    let without_notes = pixels(page.size, |context| {
        // SAFETY: as above.
        unsafe { pdf_page.setDisplaysAnnotations(false) };
        draw_plain(pdf_page, context);
    })?;
    let without_notes = Picture::of(&without_notes);
    let is_kept = |square: &Square| before.keeps_note(&after, &without_notes, *square);
    Some(squares.iter().all(|(_, square)| is_kept(square)))
}

fn has_open_comment(page: &PDFPage) -> bool {
    let notes = notes(page);
    let mut notes = notes.iter().flat_map(|notes| notes.iter());
    // SAFETY: a plain read.
    notes.any(|note| is_comment_window(&note) && unsafe { note.isOpen() })
}

fn draw_plain(page: &PDFPage, context: &CGContext) {
    // SAFETY: a plain call on the thread that opened the document.
    unsafe { page.drawWithBox_toContext(PDFDisplayBox::CropBox, context) };
}

fn page_size(size: CGSize) -> PageSize {
    PageSize {
        width: size.width,
        height: size.height,
    }
}

fn pixels(size: CGSize, draw: impl FnOnce(&CGContext)) -> Option<Pixels> {
    let pixels = draw_on_white(
        size_in_pixels(page_size(size), WIDTH).ok()?,
        0,
        |context, area| {
            CGContext::scale_ctm(
                Some(context),
                area.size.width / size.width,
                area.size.height / size.height,
            );
            draw(context);
        },
    );
    pixels.ok()
}

/// The brightness of each pixel, blurred.
struct Picture {
    width: usize,
    height: usize,
    light: Vec<u8>,
}

/// Each pixel becomes the average of itself and those right of it.
fn blur_rows(light: &[u8], width: usize) -> Vec<u8> {
    let mut blurred = Vec::with_capacity(light.len());
    for row in light.chunks(width) {
        for x in 0..width {
            let square = &row[x..(x + BLUR).min(width)];
            let sum: usize = square.iter().map(|light| usize::from(*light)).sum();
            blurred.push((sum / square.len()) as u8);
        }
    }
    blurred
}

fn on_its_side(light: &[u8], width: usize) -> Vec<u8> {
    let mut turned = Vec::with_capacity(light.len());
    for x in 0..width {
        turned.extend(light[x..].iter().step_by(width));
    }
    turned
}

/// A part of a picture in pixels; `right` and `bottom` are just outside.
#[derive(Clone, Copy)]
struct Square {
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
}

impl Square {
    fn holds(&self, x: usize, y: usize) -> bool {
        (self.left..self.right).contains(&x) && (self.top..self.bottom).contains(&y)
    }

    /// Without what is allowed to differ.
    fn that_matters(self, note: &PDFAnnotation) -> Square {
        // The arrow on a list is part of the viewer, not of the page.
        if is_choice(note) {
            let height = self.bottom - self.top;
            let right = self.right.saturating_sub(height).max(self.left);
            return Square { right, ..self };
        }
        match kind_of(note).as_deref() {
            // A link shows nothing but a frame.
            Some("/Link") => {
                return Square {
                    right: self.left,
                    ..self
                };
            }
            // Its frame is in another place on screen.
            Some("/FreeText") => {}
            _ => return self,
        }
        let (left, top) = (self.left + INSIDE, self.top + INSIDE);
        Square {
            left,
            top,
            right: self.right.saturating_sub(INSIDE).max(left),
            bottom: self.bottom.saturating_sub(INSIDE).max(top),
        }
    }
}

impl Picture {
    fn of(pixels: &Pixels) -> Picture {
        let light = pixels.bgra.as_chunks::<4>().0.iter().map(|[b, g, r, _]| {
            // The usual weights: green looks the brightest and blue the darkest.
            ((u32::from(*b) * 29 + u32::from(*g) * 150 + u32::from(*r) * 77) / 256) as u8
        });
        let (width, height) = (pixels.width as usize, pixels.height as usize);
        let blurred = blur_rows(&light.collect::<Vec<u8>>(), width);
        // Columns are the rows of the picture on its side.
        let blurred = blur_rows(&on_its_side(&blurred, width), height);
        Picture {
            width,
            height,
            light: on_its_side(&blurred, height),
        }
    }

    /// Where the note is, with room for its frame.
    fn square_of(&self, note: &PDFAnnotation, page: &PDFPage) -> Option<Square> {
        // SAFETY: a plain read.
        let Area {
            left,
            top,
            width,
            height,
        } = area_on_page(page, unsafe { note.bounds() })?;
        let start =
            |share: f64, side: usize| ((share * side as f64) as usize).saturating_sub(FRAME);
        let end = |share: f64, side: usize| ((share * side as f64) as usize + FRAME).min(side);
        let square = Square {
            left: start(left, self.width),
            top: start(top, self.height),
            right: end(left + width, self.width),
            bottom: end(top + height, self.height),
        };
        (square.left < square.right && square.top < square.bottom).then_some(square)
    }

    /// True if each pixel has one like it nearby in the other picture, both ways.
    fn is_near(&self, other: &Picture, leave_out: &[Square]) -> bool {
        if (self.width, self.height) != (other.width, other.height) {
            return false;
        }
        let pairs = self.light.iter().zip(&other.light).enumerate();
        let mut far = pairs.filter(|(_, (a, b))| a.abs_diff(**b) > LIMIT);
        far.all(|(ix, (a, b))| {
            let (x, y) = (ix % self.width, ix / self.width);
            leave_out.iter().any(|square| square.holds(x, y))
                || (other.has_near(x, y, *a) && self.has_near(x, y, *b))
        })
    }

    fn has_near(&self, x: usize, y: usize, light: u8) -> bool {
        let columns = x.saturating_sub(REACH)..(x + REACH + 1).min(self.width);
        let mut rows = y.saturating_sub(REACH)..(y + REACH + 1).min(self.height);
        rows.any(|y| {
            let row = &self.light[y * self.width..][columns.clone()];
            row.iter().any(|near| near.abs_diff(light) <= LIMIT)
        })
    }

    /// True if `after` still shows what the notes in `square` add to the page, and nothing else.
    fn keeps_note(&self, after: &Picture, without_notes: &Picture, square: Square) -> bool {
        let (mut wrong, mut whole_note) = (0, 0);
        for y in square.top..square.bottom {
            for ix in y * self.width + square.left..y * self.width + square.right {
                let light = self.light[ix];
                let note = light
                    .abs_diff(without_notes.light[ix])
                    .saturating_sub(NOISE);
                let allowed = if note > 0 { NOISE } else { LIMIT };
                whole_note += u32::from(note);
                wrong += u32::from(light.abs_diff(after.light[ix]).saturating_sub(allowed));
            }
        }
        wrong <= (whole_note / 2).max(SPECK)
    }
}
