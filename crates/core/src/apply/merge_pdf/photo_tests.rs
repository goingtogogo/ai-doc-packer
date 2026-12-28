//! Photos and scans: turned the right way, whole, and without anything but the picture.

use pdf_extract::{Dictionary, Object, Stream};

use super::image::convert_image;
use super::*;
use crate::extract::pdf::tests::{build_pdf, save};
use crate::preview::{Pixels, PreviewFile};

/// A JPEG with the colour (red, green, blue) that `colour` gives for each pixel.
pub(crate) fn jpeg_of(width: u32, height: u32, colour: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
    convert_image(&bmp_of(width, height, colour), "public.jpeg").unwrap()
}

/// An uncompressed BMP is a 54-byte header and the pixels, from the bottom row up. The width
/// must be a multiple of 4.
fn bmp_of(width: u32, height: u32, colour: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
    let mut bmp = b"BM".to_vec();
    for value in [54 + width * height * 3, 0, 54, 40, width, height] {
        bmp.extend(value.to_le_bytes());
    }
    bmp.extend([1, 0, 24, 0]);
    bmp.extend([0; 24]);
    for y in (0..height).rev() {
        for x in 0..width {
            let [red, green, blue] = colour(x, y);
            bmp.extend([blue, green, red]);
        }
    }
    bmp
}

const PHONE: &[u8] = b"SecretPhone\0";
const AUTHOR: &[u8] = b"SecretAuthor";
/// 51 degrees, 30 minutes, 12.34 seconds, as three fractions.
const PLACE: [u32; 6] = [51, 1, 30, 1, 1234, 100];

/// What a phone writes: its name, the author, how to turn the photo, and where it was taken.
fn exif(orientation: u8) -> Vec<u8> {
    let entry = |tag: u16, kind: u16, count: u32, value: [u8; 4]| {
        let head = [tag.to_be_bytes(), kind.to_be_bytes()].concat();
        [&head[..], &count.to_be_bytes(), &value].concat()
    };
    // The texts and the place follow the two lists: 8 + 2 + 4 * 12 + 4 and 2 + 2 * 12 + 4.
    let (gps, texts) = (62, 92_u32);
    let place = texts + 24;
    let mut tiff = b"MM\0\x2a\0\0\0\x08\0\x04".to_vec();
    tiff.extend(entry(0x0110, 2, 12, texts.to_be_bytes()));
    tiff.extend(entry(0x0112, 3, 1, [0, orientation, 0, 0]));
    tiff.extend(entry(0x013B, 2, 12, (texts + 12).to_be_bytes()));
    tiff.extend(entry(0x8825, 4, 1, u32::to_be_bytes(gps)));
    tiff.extend([0; 4]);
    tiff.extend([0, 2]);
    tiff.extend(entry(1, 2, 2, *b"N\0\0\0"));
    tiff.extend(entry(2, 5, 3, place.to_be_bytes()));
    tiff.extend([0; 4]);
    tiff.extend(PHONE);
    tiff.extend(AUTHOR);
    tiff.extend(PLACE.iter().flat_map(|part| part.to_be_bytes()));
    [b"Exif\0\0", &tiff[..]].concat()
}

/// `jpeg` with these parts at its start: the letter of the kind, and the content.
fn with_parts(jpeg: &[u8], parts: &[(u8, &[u8])]) -> Vec<u8> {
    let mut out = jpeg[..2].to_vec();
    for (kind, content) in parts {
        out.extend([0xFF, *kind]);
        out.extend(u16::try_from(content.len() + 2).unwrap().to_be_bytes());
        out.extend(*content);
    }
    out.extend(&jpeg[2..]);
    out
}

fn pdf_with_photo(photo: Vec<u8>, filter: &str, width: u32, height: u32) -> Vec<u8> {
    let mut doc = build_pdf(&[None]);
    let mut image = Dictionary::new();
    image.set("Type", "XObject");
    image.set("Subtype", "Image");
    image.set("Width", i64::from(width));
    image.set("Height", i64::from(height));
    image.set("ColorSpace", "DeviceRGB");
    image.set("BitsPerComponent", 8);
    image.set("Filter", filter);
    let image = doc.add_object(Stream::new(image, photo));
    let content = b"q 400 0 0 400 50 200 cm /Photo Do Q".to_vec();
    let content = doc.add_object(Stream::new(Dictionary::new(), content));
    let page = doc.get_pages()[&1];
    let page = doc.get_dictionary_mut(page).unwrap();
    let photos = Dictionary::from_iter([("Photo", Object::Reference(image))]);
    page.set(
        "Resources",
        Dictionary::from_iter([("XObject", Object::from(photos))]),
    );
    page.set("Contents", content);
    save(&mut doc)
}

fn holds(bytes: &[u8], part: &[u8]) -> bool {
    bytes.windows(part.len()).any(|bytes| bytes == part)
}

fn merge_one(kind: FileKind, bytes: Vec<u8>) -> Vec<u8> {
    let merged = merge(vec![(kind, bytes)]).unwrap();
    assert_eq!(merged.skipped, []);
    merged.bytes
}

fn corpus(name: &str) -> Vec<u8> {
    let corpus = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/corpus/v1/jordan/"
    );
    std::fs::read(format!("{corpus}{name}")).unwrap()
}

#[test]
fn nothing_but_the_picture_of_a_photo_gets_into_the_pdf() {
    let plain = jpeg_of(400, 300, |x, y| [(x / 2) as u8, (y / 2) as u8, 90]);
    let place: Vec<u8> = PLACE.iter().flat_map(|part| part.to_be_bytes()).collect();
    let exif = exif(1);
    let mut photo = with_parts(
        &plain,
        &[
            (0xE1, &exif),
            (0xE1, b"http://ns.adobe.com/xap/1.0/\0<x>SecretXmp</x>"),
            (0xED, b"Photoshop 3.0\08BIM\x04\x04SecretIptc"),
            (0xFE, b"SecretComment"),
            (0xE2, b"MPF\0SecretSecondPicture"),
        ],
    );
    photo.extend(b"SecretAfterTheEnd");
    let heic = convert_image(&photo, "public.heic").unwrap();
    assert!(
        holds(&heic, b"SecretPhone"),
        "the HEIC has no details to lose"
    );
    let in_pdf = pdf_with_photo(photo.clone(), "DCTDecode", 400, 300);
    for (name, kind, file) in [
        ("JPEG", FileKind::Jpeg, photo),
        ("HEIC", FileKind::Heic, heic),
        ("a photo in a PDF", FileKind::Pdf, in_pdf),
    ] {
        let pdf = merge_one(kind, file);
        for secret in [b"Secret", &b"Exif"[..], b"http://ns.adobe.com", &place] {
            assert!(!holds(&pdf, secret), "{name}: {}", secret.escape_ascii());
        }
    }
}

#[test]
fn the_picture_and_its_colours_stay_byte_for_byte() {
    let jpeg = corpus("passport-photo.jpg");
    let place = |part: &[u8]| jpeg.windows(part.len()).position(|bytes| bytes == part);
    // The profile's first number is its length.
    let profile = place(b"ICC_PROFILE\0").unwrap() + 14;
    let length = u32::from_be_bytes(*jpeg[profile..].first_chunk().unwrap());
    let profile = &jpeg[profile..profile + length as usize];
    // From the first table to the end.
    let picture = &jpeg[place(&[0xFF, 0xDB]).unwrap()..];

    let photo = merge_one(FileKind::Jpeg, with_parts(&jpeg, &[(0xFE, b"Secret")]));
    // And from a PDF that holds it, such as a scan.
    let scan = merge_one(FileKind::Pdf, photo.clone());
    for pdf in [&photo, &scan] {
        assert!(holds(pdf, picture) && holds(pdf, profile) && !holds(pdf, b"Secret"));
    }
}

/// Some PDFs pack a photo once more. The details must not hide in there.
#[test]
fn a_photo_packed_twice_in_a_pdf_comes_out_without_its_details() {
    let jpeg = jpeg_of(400, 300, |x, y| [(x / 2) as u8, (y / 2) as u8, 90]);
    let jpeg = with_parts(&jpeg, &[(0xFE, b"SecretComment")]);
    let hex: String = jpeg.iter().map(|byte| format!("{byte:02x}")).collect();
    let mut zipped = Stream::new(Dictionary::new(), jpeg);
    zipped.compress().unwrap();
    for (packing, bytes) in [
        ("ASCIIHexDecode", format!("{hex}>").into_bytes()),
        ("FlateDecode", zipped.content),
    ] {
        let pdf = pdf_with_photo(bytes, "DCTDecode", 400, 300);
        let mut doc = Document::load_mem(&pdf).unwrap();
        let is_image = |stream: &&mut Stream| stream.dict.has(b"Width");
        let streams = doc.objects.values_mut();
        let mut streams = streams.filter_map(|object| object.as_stream_mut().ok());
        let filters = [packing, "DCTDecode"].map(Object::from).to_vec();
        let image = streams.find(is_image).unwrap();
        image.dict.set("Filter", filters);

        let merged = merge_one(FileKind::Pdf, save(&mut doc));

        // Not packed twice any more, so the search sees everything.
        let merged = Document::load_mem(&merged).unwrap();
        let mut photos = 0;
        for object in merged.objects.values() {
            if let Object::Stream(stream) = object
                && stream.dict.has(b"Width")
            {
                assert_eq!(stream.filters().unwrap(), [b"DCTDecode"]);
                assert!(!holds(&stream.content, b"Secret"));
                photos += 1;
            }
        }
        assert_eq!(photos, 1);
    }
}

/// The colours a quarter in from each corner of the image in the middle of the picture.
fn corners(pixels: &Pixels, is_tall: bool) -> [[bool; 3]; 4] {
    let (width, height) = (f64::from(pixels.width), f64::from(pixels.height));
    let shape = if is_tall { 0.5 } else { 2.0 };
    let shown = (width.min(height * shape), height.min(width / shape));
    [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)].map(|(x, y)| {
        let x = (width / 2.0 + x * shown.0 / 4.0) as usize;
        let y = (height / 2.0 + y * shown.1 / 4.0) as usize;
        let pixel = (y * pixels.width as usize + x) * 4;
        [2, 1, 0].map(|colour| pixels.bgra[pixel + colour] > 128)
    })
}

#[test]
fn a_photo_stored_in_any_of_the_8_ways_looks_as_in_the_preview() {
    let colours = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [0, 0, 0]];
    let stored = jpeg_of(400, 200, |x, y| colours[(x / 200 + 2 * (y / 100)) as usize]);
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("photo.jpg");
    let mut seen = Vec::new();
    for orientation in 1..=8 {
        let photo = with_parts(&stored, &[(0xE1, &exif(orientation))]);
        std::fs::write(&path, &photo).unwrap();
        let preview = PreviewFile::open(&path).unwrap().draw(0, 400, 0).unwrap();
        let pdf = PreviewFile::from_pdf(&merge_one(FileKind::Jpeg, photo)).unwrap();
        let is_tall = orientation > 4;
        let expected = corners(&preview, is_tall);
        let found = corners(&pdf.draw(0, 600, 0).unwrap(), is_tall);
        assert_eq!(found, expected, "orientation {orientation}");
        assert!(!seen.contains(&expected), "orientation {orientation}");
        seen.push(expected);
    }
}

/// macOS fills up the rest with grey or black.
#[test]
fn a_cut_photo_is_left_out() {
    for (kind, name) in [
        (FileKind::Jpeg, "passport-photo.jpg"),
        (FileKind::Png, "payslip-2026-10-scan.png"),
        (FileKind::Heic, "IMG_0412.HEIC"),
    ] {
        let photo = corpus(name);
        for percent in [30, 60, 95] {
            let cut = photo[..photo.len() * percent / 100].to_vec();
            let merged = merge(vec![(kind, cut)]).unwrap();
            assert_eq!(
                merged.skipped,
                [(0, ExportSkip::Unreadable)],
                "{name} {percent}"
            );
        }
        merge_one(kind, photo);
    }
    // Some scanners leave out the end marker, and no part of the picture is missing then.
    let photo = corpus("passport-photo.jpg");
    merge_one(FileKind::Jpeg, photo[..photo.len() - 2].to_vec());
}

/// JPEG 2000, as some scanners put it into a PDF: as a file with boxes, or the picture alone.
#[test]
fn a_jpeg_2000_in_a_pdf_stays_without_its_details() {
    let bmp = bmp_of(400, 300, |x, y| [(x / 2) as u8, (y / 2) as u8, 90]);
    let file = convert_image(&bmp, "public.jpeg-2000").unwrap();
    let place = |part: &[u8]| file.windows(part.len()).position(|bytes| bytes == part);
    let (box_at, start) = (
        place(b"jp2c").unwrap() - 4,
        place(&[0xFF, 0x4F, 0xFF, 0x51]).unwrap(),
    );
    let size = 4 + usize::from(u16::from_be_bytes([file[start + 4], file[start + 5]]));
    let picture = [
        &file[start..start + size],
        b"\xFF\x64\x00\x11\x00\x01SecretComment",
        &file[start + size..],
    ]
    .concat();
    let boxes = [
        &file[..box_at],
        b"\x00\x00\x00\x11xml SecretXml",
        b"\x00\x00\x00\x00jp2c",
        &picture[..],
    ]
    .concat();
    for photo in [picture, boxes] {
        let pdf = merge_one(FileKind::Pdf, pdf_with_photo(photo, "JPXDecode", 400, 300));
        assert!(holds(&pdf, b"JPXDecode") && !holds(&pdf, b"Secret"));
    }
}
