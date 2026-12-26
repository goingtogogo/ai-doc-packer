//! These draw with the real PDFKit and ImageIO, so they run on macOS only. They check where
//! the ink lands, not just the size: a page turned the wrong way has the right size too.

use std::path::{Path, PathBuf};

use objc2_core_foundation::{CFDictionary, CFNumber, CFString, CFType, CFURL};
use objc2_core_graphics::{CGBitmapContextCreateImage, CGContext};
use objc2_image_io::{CGImageDestination, kCGImagePropertyOrientation};
use pdf_extract::{Dictionary, Document, Object, ObjectId, Stream};
use tempfile::TempDir;

use super::*;
use crate::extract::pdf::tests::{build_pdf, save};

const WHITE: [u8; 4] = [255, 255, 255, 255];

pub(super) fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(name)
}

impl Pixels {
    /// The pixel at a share of the width and height, from the top left.
    fn at(&self, x: f64, y: f64) -> [u8; 4] {
        let column = (f64::from(self.width) * x) as usize;
        let row = (f64::from(self.height) * y) as usize;
        let start = (row * self.width as usize + column) * 4;
        self.bgra[start..start + 4].try_into().unwrap()
    }

    fn is_red_at(&self, x: f64, y: f64) -> bool {
        let [blue, green, red, alpha] = self.at(x, y);
        red > 200 && green < 80 && blue < 80 && alpha == 255
    }

    fn has_ink(&self) -> bool {
        self.bgra.as_chunks::<4>().0.iter().any(|p| p[1] < 128)
    }
}

pub(super) fn page_dict(doc: &mut Document, page: ObjectId) -> &mut Dictionary {
    doc.get_object_mut(page).unwrap().as_dict_mut().unwrap()
}

/// One A4 page (595 x 842) with a red square in its top left corner.
fn pdf_with_red_corner() -> (Document, ObjectId) {
    let mut doc = build_pdf(&[None]);
    let page = doc.get_pages()[&1];
    let red = Stream::new(Dictionary::new(), b"1 0 0 rg 0 692 150 150 re f".to_vec());
    let red = doc.add_object(red);
    page_dict(&mut doc, page).set("Contents", Object::Reference(red));
    (doc, page)
}

pub(super) fn rect(numbers: [i64; 4]) -> Object {
    Object::Array(numbers.into_iter().map(Object::Integer).collect())
}

pub(super) fn write(dir: &TempDir, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

fn draw(path: &Path, width_px: u32) -> Result<Pixels, PreviewError> {
    PreviewFile::open(path)?.draw(0, width_px, 0)
}

#[test]
fn a_pdf_page_is_drawn_upright_at_the_asked_width() {
    let dir = TempDir::new().unwrap();
    let (mut doc, _) = pdf_with_red_corner();
    let pixels = draw(&write(&dir, "a.pdf", &save(&mut doc)), 595).unwrap();

    assert_eq!((pixels.width, pixels.height), (595, 842));
    assert_eq!(pixels.bgra.len(), 595 * 842 * 4);
    assert!(pixels.is_red_at(0.05, 0.05));
    assert_eq!(pixels.at(0.95, 0.05), WHITE);
    assert_eq!(pixels.at(0.05, 0.95), WHITE);
}

#[test]
fn a_rotated_page_is_turned_with_its_ink() {
    let dir = TempDir::new().unwrap();
    let (mut doc, page) = pdf_with_red_corner();
    page_dict(&mut doc, page).set("Rotate", Object::Integer(90));
    let path = write(&dir, "a.pdf", &save(&mut doc));

    let file = PreviewFile::open(&path).unwrap();
    let size = file.page_sizes()[0];
    assert_eq!((size.width, size.height), (842.0, 595.0));
    // Clockwise, so the top left corner is now the top right one.
    let pixels = file.draw(0, 842, 0).unwrap();
    assert_eq!((pixels.width, pixels.height), (842, 595));
    assert!(pixels.is_red_at(0.95, 0.05));
    assert_eq!(pixels.at(0.05, 0.05), WHITE);
}

#[test]
fn a_page_the_user_turns_moves_its_ink_clockwise() {
    let dir = TempDir::new().unwrap();
    let (mut doc, _) = pdf_with_red_corner();
    let pdf = write(&dir, "a.pdf", &save(&mut doc));
    let photo = dir.path().join("photo.png");
    write_photo(&photo, "public.png", 1); // red at its left end

    let file = PreviewFile::open(&pdf).unwrap();
    // Where the top left corner goes with each quarter turn.
    for (turns, x, y) in [(1, 0.95, 0.05), (2, 0.95, 0.95), (3, 0.05, 0.95)] {
        let pixels = file.draw(0, 400, turns).unwrap();
        assert_eq!(pixels.width, 400);
        assert_eq!(pixels.width > pixels.height, turns != 2);
        assert!(pixels.is_red_at(x, y), "{turns} turns");
        assert_eq!(pixels.at(1.0 - x, 1.0 - y), WHITE, "{turns} turns");
    }
    assert_eq!(file.draw(0, 400, 4), file.draw(0, 400, 0));

    let file = PreviewFile::open(&photo).unwrap();
    let pixels = file.draw(0, 100, 1).unwrap();
    assert_eq!((pixels.width, pixels.height), (20, 40));
    assert!(pixels.is_red_at(0.5, 0.1));
    assert!(!pixels.is_red_at(0.5, 0.9));
}

#[test]
fn a_page_with_no_usable_size_keeps_its_place() {
    let dir = TempDir::new().unwrap();
    let mut doc = build_pdf(&[None, None, None]);
    let second = doc.get_pages()[&2];
    page_dict(&mut doc, second).set("MediaBox", rect([0, 0, 0, 0]));
    let file = PreviewFile::open(&write(&dir, "a.pdf", &save(&mut doc))).unwrap();

    let sizes = file.page_sizes();
    assert_eq!(sizes.len(), 3);
    assert!(sizes.iter().all(|size| size.is_usable()));
}

#[test]
fn only_the_crop_box_is_drawn() {
    let dir = TempDir::new().unwrap();
    let (mut doc, page) = pdf_with_red_corner();
    // The page's top 300 points, starting 100 in from the left.
    page_dict(&mut doc, page).set("CropBox", rect([100, 542, 400, 842]));
    let pixels = draw(&write(&dir, "a.pdf", &save(&mut doc)), 300).unwrap();

    assert_eq!((pixels.width, pixels.height), (300, 300));
    assert!(pixels.is_red_at(0.05, 0.05));
    assert_eq!(pixels.at(0.3, 0.05), WHITE);
}

#[test]
fn a_filled_form_field_is_drawn() {
    let dir = TempDir::new().unwrap();
    let mut doc = build_pdf(&[None]);
    let page = doc.get_pages()[&1];
    let mut field = Dictionary::new();
    field.set("Type", Object::Name(b"Annot".to_vec()));
    field.set("Subtype", Object::Name(b"Widget".to_vec()));
    field.set("FT", Object::Name(b"Tx".to_vec()));
    field.set("T", Object::string_literal("full_name"));
    field.set("V", Object::string_literal("Alex Example"));
    field.set("DA", Object::string_literal("/Helv 24 Tf 0 g"));
    field.set("Rect", rect([50, 700, 400, 740]));
    let field = doc.add_object(field);
    page_dict(&mut doc, page).set("Annots", Object::Array(vec![Object::Reference(field)]));
    let mut form = Dictionary::new();
    form.set("Fields", Object::Array(vec![Object::Reference(field)]));
    doc.catalog_mut()
        .unwrap()
        .set("AcroForm", Object::Dictionary(form));

    let pixels = draw(&write(&dir, "form.pdf", &save(&mut doc)), 595).unwrap();

    assert!(pixels.has_ink());
}

#[test]
fn every_page_size_is_known_and_a_page_past_the_end_is_an_error() {
    let file = PreviewFile::open(&fixture("scanned-pdf/sample-scanned.pdf")).unwrap();
    let sizes = file.page_sizes();
    assert_eq!(sizes.len(), 2);
    assert!(sizes[0].height > sizes[0].width);
    assert!(sizes[1].width > sizes[1].height);
    assert!(file.draw(1, 300, 0).unwrap().has_ink());
    assert_eq!(file.draw(2, 300, 0), Err(PreviewError::CantShow));
}

#[test]
fn a_background_thread_draws_the_same_pixels() {
    let path = fixture("corpus/v1/jordan/passport.pdf");
    let here = draw(&path, 720).unwrap();
    let there = std::thread::spawn(move || draw(&path, 720).unwrap());
    assert!(here.has_ink());
    assert!(here == there.join().unwrap());
}

#[test]
fn every_document_in_the_corpus_is_drawn() {
    for person in ["jordan", "priya"] {
        for entry in std::fs::read_dir(fixture("corpus/v1").join(person)).unwrap() {
            let path = entry.unwrap().path();
            let pixels = draw(&path, 400).unwrap_or_else(|err| panic!("{path:?}: {err}"));
            assert!(pixels.has_ink(), "{path:?} is blank");
        }
    }
}

/// A 40 x 20 image with a red left end, saved with an EXIF orientation.
fn write_photo(path: &Path, kind: &'static str, orientation: i32) {
    let mut bytes = vec![255u8; 40 * 20 * 4];
    // SAFETY: `bytes` holds 20 rows of 160 bytes and outlives the context.
    let context = unsafe {
        objc2_core_graphics::CGBitmapContextCreate(
            bytes.as_mut_ptr().cast(),
            40,
            20,
            8,
            160,
            objc2_core_graphics::CGColorSpace::new_device_rgb().as_deref(),
            objc2_core_graphics::CGImageAlphaInfo::PremultipliedLast.0,
        )
    }
    .unwrap();
    CGContext::set_rgb_fill_color(Some(&context), 1.0, 0.0, 0.0, 1.0);
    let left_end = objc2_core_foundation::CGRect::new(
        objc2_core_foundation::CGPoint::new(0.0, 0.0),
        objc2_core_foundation::CGSize::new(16.0, 20.0),
    );
    CGContext::fill_rect(Some(&context), left_end);
    let image = CGBitmapContextCreateImage(Some(&context)).unwrap();
    let url = CFURL::from_file_path(path).unwrap();
    let orientation = CFNumber::new_i32(orientation);
    let value: &CFType = &orientation;
    // SAFETY: valid arguments; the one property has the type ImageIO documents for it.
    unsafe {
        let options = CFDictionary::from_slices(&[kCGImagePropertyOrientation], &[value]);
        let kind = CFString::from_static_str(kind);
        let file = CGImageDestination::with_url(&url, &kind, 1, None).unwrap();
        file.add_image(&image, Some(options.as_opaque()));
        assert!(file.finalize());
    }
}

#[test]
fn a_phone_photo_is_turned_the_right_way_up() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("photo.jpg");
    // 6: turn it a quarter clockwise, so the left end becomes the top.
    write_photo(&path, "public.jpeg", 6);

    let file = PreviewFile::open(&path).unwrap();
    let size = file.page_sizes()[0];
    assert_eq!((size.width, size.height), (20.0, 40.0));
    let pixels = file.draw(0, 20, 0).unwrap();
    assert_eq!((pixels.width, pixels.height), (20, 40));
    assert!(pixels.is_red_at(0.5, 0.1));
    assert!(!pixels.is_red_at(0.5, 0.9));
}

#[test]
fn an_image_is_made_smaller_but_never_larger() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("photo.png");
    write_photo(&path, "public.png", 1);
    let small = draw(&path, 10).unwrap();
    assert_eq!((small.width, small.height), (10, 5));
    assert!(small.is_red_at(0.1, 0.5));
    let full = draw(&path, 1000).unwrap();
    assert_eq!((full.width, full.height), (40, 20));

    let heic = draw(&fixture("corpus/v1/jordan/IMG_0412.HEIC"), 300).unwrap();
    assert_eq!(heic.width, 300);
}

#[test]
fn a_locked_pdf_says_so_unless_only_changing_it_needs_the_password() {
    use pdf_extract::{EncryptionState, EncryptionVersion, Permissions};
    let dir = TempDir::new().unwrap();
    let encrypted = |user_password: &str| {
        let mut doc = build_pdf(&[Some("Secret page")]);
        let version = EncryptionVersion::V2 {
            document: &doc,
            owner_password: "owner",
            user_password,
            key_length: 128,
            permissions: Permissions::all(),
        };
        let state = EncryptionState::try_from(version).unwrap();
        doc.encrypt(&state).unwrap();
        save(&mut doc)
    };
    let locked = write(&dir, "locked.pdf", &encrypted("user"));
    assert_eq!(draw(&locked, 300), Err(PreviewError::Locked));
    let readable = write(&dir, "readable.pdf", &encrypted(""));
    assert!(draw(&readable, 300).unwrap().has_ink());
}

#[test]
fn files_that_cannot_be_shown_are_errors_not_blank_pages() {
    let dir = TempDir::new().unwrap();
    for name in ["broken.pdf", "broken.png", "broken.jpg", "broken.heic"] {
        let path = write(&dir, name, b"not a document");
        assert_eq!(draw(&path, 300), Err(PreviewError::CantShow), "{name}");
    }
    let empty = write(&dir, "empty.pdf", b"");
    assert_eq!(draw(&empty, 300), Err(PreviewError::CantShow));
    let missing = dir.path().join("missing.pdf");
    assert_eq!(draw(&missing, 300), Err(PreviewError::CantShow));
    let link = dir.path().join("link.pdf");
    std::os::unix::fs::symlink(fixture("corpus/v1/jordan/passport.pdf"), &link).unwrap();
    assert_eq!(draw(&link, 300), Err(PreviewError::CantShow));
}

#[test]
fn a_photo_cut_short_is_an_error_not_a_blank_page() {
    let dir = TempDir::new().unwrap();
    let whole = std::fs::read(fixture("corpus/v1/jordan/IMG_0412.HEIC")).unwrap();
    let path = write(&dir, "cut.heic", &whole[..whole.len() * 6 / 10]);
    assert_eq!(draw(&path, 300), Err(PreviewError::CantShow));
}

#[test]
fn a_file_still_in_icloud_is_known_by_its_flag() {
    assert!(has_icloud_flag(0x4000_0000 | 0x20));
    assert!(!has_icloud_flag(0x20));
}

#[test]
fn only_a_file_with_contents_on_this_mac_is_opened() {
    assert!(may_open(true, 10, false));
    assert!(!may_open(true, 10, true)); // still in iCloud
    assert!(!may_open(true, 0, false));
    assert!(!may_open(false, 10, false));
}

#[test]
fn drawing_leaves_the_file_and_its_folder_as_they_were() {
    let dir = TempDir::new().unwrap();
    let bytes = std::fs::read(fixture("corpus/v1/jordan/passport.pdf")).unwrap();
    let path = write(&dir, "passport.pdf", &bytes);
    draw(&path, 300).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn a_very_long_page_is_kept_within_the_limit() {
    let page = |width, height| PageSize { width, height };
    assert_eq!(size_in_pixels(page(100.0, 10_000.0), 720), Ok((41, 4096)));
    assert_eq!(size_in_pixels(page(595.0, 842.0), 9000).unwrap().1, 4096);
    for broken in [page(0.0, 10.0), page(10.0, f64::NAN), page(-5.0, 10.0)] {
        assert_eq!(size_in_pixels(broken, 720), Err(PreviewError::CantShow));
    }
}
