//! macOS copies a JPEG or JPEG 2000 into a PDF with everything in the file: where the photo was taken, the
//! phone, the author, comments. A pack is sent to offices, so only the picture may go in.

use pdf_extract::{Document, Object, Stream};

/// `pdf`, which CoreGraphics has just written, with nothing but the picture in each photo.
pub(super) fn without_photo_details(pdf: &[u8]) -> Option<Vec<u8>> {
    let mut doc = Document::load_mem(pdf).ok()?;
    for object in doc.objects.values_mut() {
        if let Object::Stream(stream) = object
            && let Some(clean) = clean_picture(stream)
        {
            stream.set_content(clean);
        }
    }
    let mut clean = Vec::new();
    doc.save_to(&mut clean).ok()?;
    Some(clean)
}

/// `None` if the stream is no photo. One that can't be cleaned comes out empty: its page then
/// looks different, and its document is left out.
fn clean_picture(stream: &Stream) -> Option<Vec<u8>> {
    let clean = match stream.filters().ok()?[..] {
        [b"DCTDecode"] => clean_jpeg(&stream.content),
        [b"JPXDecode"] => clean_jpeg_2000(&stream.content),
        // Packed once more. CoreGraphics doesn't write that, and it could not be cleaned.
        ref filters
            if filters
                .iter()
                .any(|name| [&b"DCTDecode"[..], b"JPXDecode"].contains(name)) =>
        {
            None
        }
        _ => return None,
    };
    Some(clean.unwrap_or_default())
}

const START: u8 = 0xD8;
const END: u8 = 0xD9;
const PIXELS: u8 = 0xDA;

/// A JPEG is a row of parts: 0xFF, a letter for the kind, a length and the content. The pixels
/// follow the last one without a length.
fn clean_jpeg(jpeg: &[u8]) -> Option<Vec<u8>> {
    let mut rest = jpeg.strip_prefix(&[0xFF, START])?;
    let mut clean = vec![0xFF, START];
    loop {
        // Stray bytes between two parts are skipped, as image readers do.
        let marker = rest.iter().position(|byte| *byte == 0xFF)?;
        rest = &rest[marker..];
        let marker = rest.iter().position(|byte| *byte != 0xFF)?;
        let kind = rest[marker];
        rest = &rest[marker + 1..];
        if kind == END {
            // Phones put more pictures and notes behind the end.
            clean.extend([0xFF, END]);
            return Some(clean);
        }
        let length = usize::from(u16::from_be_bytes(*rest.first_chunk()?));
        let part = rest.get(..length)?;
        rest = &rest[length..];
        if belongs_to_picture(kind, part.get(2..)?) {
            clean.extend([0xFF, kind]);
            clean.extend(part);
        }
        if kind == PIXELS {
            let end = end_of_pixels(rest);
            clean.extend(&rest[..end]);
            rest = &rest[end..];
            // Without an end marker, as some scanners write it.
            if rest.is_empty() {
                return Some(clean);
            }
        }
    }
}

/// Kinds 0xE0 to 0xEF and 0xFE are notes about the picture. Three of them say what its colours
/// mean, so they stay.
fn belongs_to_picture(kind: u8, content: &[u8]) -> bool {
    match kind {
        // A longer one also holds a small second picture.
        0xE0 => content.starts_with(b"JFIF\0") && content.len() == 14,
        0xE2 => content.starts_with(b"ICC_PROFILE\0"),
        0xEE => content.starts_with(b"Adobe"),
        0xE1..=0xEF | 0xFE => false,
        _ => true,
    }
}

/// Among pixels, 0xFF is followed by 0 or by a restart mark (0xD0 to 0xD7).
fn end_of_pixels(pixels: &[u8]) -> usize {
    let is_marker = |pair: &[u8]| pair[0] == 0xFF && !matches!(pair[1], 0 | 0xD0..=0xD7 | 0xFF);
    let end = pixels.windows(2).position(is_marker);
    end.unwrap_or(pixels.len())
}

/// Rows of boxes: a length, four letters for the kind, and the content. The picture is in `jp2c`;
/// what it needs comes before it. A PDF can also hold the picture alone.
fn clean_jpeg_2000(file: &[u8]) -> Option<Vec<u8>> {
    if file.starts_with(&[0xFF, 0x4F]) {
        return clean_codestream(file);
    }
    let mut rest = file;
    let mut clean = Vec::new();
    loop {
        let kind = rest.get(4..8)?;
        let (header, length) = match u32::from_be_bytes(*rest.first_chunk()?) {
            0 => (8, rest.len()),
            1 => {
                let length = u64::from_be_bytes(*rest.get(8..)?.first_chunk()?);
                (16, usize::try_from(length).ok()?)
            }
            length => (8, length as usize),
        };
        let content = rest.get(header..length)?;
        if kind == b"jp2c" {
            // Length 0: up to the end.
            clean.extend([0; 4]);
            clean.extend(kind);
            clean.extend(clean_codestream(content)?);
            return Some(clean);
        }
        if [b"jP  ", b"ftyp", b"jp2h"]
            .iter()
            .any(|needed| kind == *needed)
        {
            clean.extend(&rest[..length]);
        }
        rest = &rest[length..];
    }
}

/// Parts as in a JPEG; the pixels start with 0x90, and 0x64 is a comment.
fn clean_codestream(picture: &[u8]) -> Option<Vec<u8>> {
    let mut rest = picture;
    let (start, after_start) = rest.split_at_checked(2)?;
    let mut clean = start.to_vec();
    rest = after_start;
    loop {
        let [_, kind, high, low] = *rest.first_chunk()?;
        if kind == 0x90 {
            clean.extend(rest);
            return Some(clean);
        }
        let part = rest.get(..2 + usize::from(u16::from_be_bytes([high, low])))?;
        if kind != 0x64 {
            clean.extend(part);
        }
        rest = &rest[part.len()..];
    }
}
