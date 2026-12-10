//! Rendering scanned PDF pages to PNG for the vision role (spec §7.2; spike #39,
//! docs/spikes/scanned-pdf.md). macOS draws them with its own CoreGraphics engine, the
//! one behind Preview; it implements `PdfRenderer` (in `extract.rs`).
//!
//! CoreGraphics opens PDFs by path, so the renderer writes the hash-checked bytes it is
//! given to a random-named file in the cache folder, renders the PNG next to it, reads it
//! back and removes both. It never sees the user's file.

#[cfg(target_os = "macos")]
use std::fs::{self, OpenOptions};
#[cfg(target_os = "macos")]
use std::io::Write;
use std::path::PathBuf;

use super::PdfRenderer;
#[cfg(target_os = "macos")]
use super::TempFiles;

/// 150 dpi keeps 7 pt small print readable; 72 dpi loses it, and more adds pixels (and
/// prompt tokens) but no readability on the spike's sample (spike §3).
pub const RENDER_DPI: f64 = 150.0;

/// Why a page could not be rendered. No variant holds a path or PDF text: a path names
/// the user's files, and these errors can end up in logs.
#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("rendering PDFs is not supported on this platform")]
    NotSupported,
    /// CoreGraphics could not open the file as a PDF.
    #[error("the PDF could not be opened for rendering")]
    Unreadable,
    /// Password-protected. Checked before drawing: `sips` draws a blank page here and
    /// reports success, and we would pay to send that blank page (spike §2).
    #[error("the PDF is locked with a password, not rendered")]
    Locked,
    /// The page number is past the end, or the page could not be loaded. Never skipped:
    /// a missing page would silently drop part of a document.
    #[error("page {page} of the PDF could not be loaded")]
    PageMissing { page: u32 },
    #[error("could not create the image for page {page}")]
    Bitmap { page: u32 },
    #[error("could not write the PNG for page {page}")]
    WritePng { page: u32 },
    /// Writing or reading our temporary files in the cache folder.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// The macOS renderer: CoreGraphics draws the page at `RENDER_DPI`, ImageIO writes the PNG.
/// On other platforms every page is `RenderError::NotSupported`, so core still builds and
/// a scanned PDF fails with that error instead of crashing.
pub struct CoreGraphicsRenderer {
    /// The app's cache folder, for the temporary PDF and PNG. Never a folder the user
    /// added.
    pub cache_dir: PathBuf,
}

impl PdfRenderer for CoreGraphicsRenderer {
    #[cfg(target_os = "macos")]
    fn render_page(&self, pdf: &[u8], page: u32) -> Result<Vec<u8>, RenderError> {
        fs::create_dir_all(&self.cache_dir)?;
        // Random names, so two extractions running at once never share a file; both
        // files are removed on every path out of here.
        let name = uuid::Uuid::new_v4();
        let input = self.cache_dir.join(format!("{name}.pdf"));
        let output = self.cache_dir.join(format!("{name}.png"));
        let _cleanup = TempFiles(vec![input.clone(), output.clone()]);

        // create_new: never overwrite a file that is already there.
        let mut copy = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&input)?;
        copy.write_all(pdf)?;
        drop(copy);

        macos::render_file(&input, page, RENDER_DPI, &output)?;
        Ok(fs::read(&output)?)
    }

    #[cfg(not(target_os = "macos"))]
    fn render_page(&self, _pdf: &[u8], _page: u32) -> Result<Vec<u8>, RenderError> {
        Err(RenderError::NotSupported)
    }
}

/// The spike's prototype (`spikes/scanned-pdf/rust-render`), whose output matched the
/// Swift/PDFKit reference pixel for pixel, with its errors made explicit.
#[cfg(target_os = "macos")]
mod macos {
    use std::path::Path;
    use std::ptr;

    use objc2_core_foundation::{CFString, CFURL, CGFloat, CGPoint, CGRect, CGSize};
    use objc2_core_graphics::{
        CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGContext,
        CGImageAlphaInfo, CGInterpolationQuality, CGPDFBox, CGPDFDocument, CGPDFPage,
        kCGColorSpaceSRGB,
    };
    use objc2_image_io::CGImageDestination;

    use super::RenderError;

    /// Renders page `number` (from 1) of the PDF at `input` to a PNG at `output`.
    pub fn render_file(
        input: &Path,
        number: u32,
        dpi: f64,
        output: &Path,
    ) -> Result<(), RenderError> {
        let url = CFURL::from_file_path(input).ok_or(RenderError::Unreadable)?;
        let doc = CGPDFDocument::with_url(Some(&url)).ok_or(RenderError::Unreadable)?;
        // A locked PDF opens but draws as a blank page, so check before drawing.
        if !CGPDFDocument::is_unlocked(Some(&doc)) {
            return Err(RenderError::Locked);
        }
        // `page` returns nothing for 0 or a number past the end; the prototype skipped
        // such pages, here it is an error.
        let index =
            usize::try_from(number).map_err(|_| RenderError::PageMissing { page: number })?;
        let page = CGPDFDocument::page(Some(&doc), index)
            .ok_or(RenderError::PageMissing { page: number })?;

        // The crop box is what a viewer shows. /Rotate 90 or 270 turns the page on its
        // side, so swap width and height to get an upright image.
        let crop = CGPDFPage::box_rect(Some(&page), CGPDFBox::CropBox);
        let upright = CGPDFPage::rotation_angle(Some(&page)) % 180 == 0;
        let (width_pt, height_pt) = if upright {
            (crop.size.width, crop.size.height)
        } else {
            (crop.size.height, crop.size.width)
        };
        let scale = dpi / 72.0;
        let width_px = (width_pt * scale).round() as usize;
        let height_px = (height_pt * scale).round() as usize;
        if width_px == 0 || height_px == 0 {
            return Err(RenderError::Bitmap { page: number });
        }

        // SAFETY: reads an immutable CoreGraphics constant (a static CFString).
        let srgb = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }));
        // SAFETY: a null data pointer asks CoreGraphics to allocate and own the pixel
        // buffer; the other arguments are plain numbers and a retained colour space.
        let context = unsafe {
            CGBitmapContextCreate(
                ptr::null_mut(),
                width_px,
                height_px,
                8,
                0,
                srgb.as_deref(),
                CGImageAlphaInfo::NoneSkipLast.0,
            )
        }
        .ok_or(RenderError::Bitmap { page: number })?;

        // PDF pages can be transparent: paint white first, or the PNG gets a black
        // background.
        CGContext::set_rgb_fill_color(Some(&context), 1.0, 1.0, 1.0, 1.0);
        CGContext::fill_rect(
            Some(&context),
            rect(width_px as CGFloat, height_px as CGFloat),
        );
        CGContext::set_interpolation_quality(Some(&context), CGInterpolationQuality::High);
        CGContext::scale_ctm(Some(&context), scale, scale);
        // The drawing transform applies /Rotate and moves the crop box to the origin.
        let transform = CGPDFPage::drawing_transform(
            Some(&page),
            CGPDFBox::CropBox,
            rect(width_pt, height_pt),
            0,
            true,
        );
        CGContext::concat_ctm(Some(&context), transform);
        CGContext::draw_pdf_page(Some(&context), Some(&page));

        let image = CGBitmapContextCreateImage(Some(&context))
            .ok_or(RenderError::Bitmap { page: number })?;
        let out_url =
            CFURL::from_file_path(output).ok_or(RenderError::WritePng { page: number })?;
        let png = CFString::from_static_str("public.png");
        // SAFETY: plain ImageIO calls with valid, retained arguments and no options
        // dictionary.
        let saved = unsafe {
            match CGImageDestination::with_url(&out_url, &png, 1, None) {
                Some(destination) => {
                    destination.add_image(&image, None);
                    destination.finalize()
                }
                None => false,
            }
        };
        if !saved {
            return Err(RenderError::WritePng { page: number });
        }
        Ok(())
    }

    /// A rectangle at the origin.
    fn rect(width: CGFloat, height: CGFloat) -> CGRect {
        CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(width, height))
    }
}

/// These draw with the real CoreGraphics, so they run on macOS only (the core-macos CI
/// job). The extraction flow around the renderer is tested everywhere with a fake one.
#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::extract::pdf::tests::{build_pdf, save};
    use std::path::Path;
    use tempfile::TempDir;

    use objc2_core_foundation::{CFURL, CGPoint, CGRect, CGSize};
    use objc2_core_graphics::{
        CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
        kCGColorSpaceSRGB,
    };
    use objc2_image_io::CGImageSource;

    /// A decoded PNG: width, height and RGBX bytes, 4 per pixel.
    struct Pixels {
        width: usize,
        height: usize,
        rgbx: Vec<u8>,
    }

    impl Pixels {
        /// Decodes `png` with ImageIO, so the test checks the bytes the model would get.
        fn decode(png: &[u8], dir: &Path) -> Pixels {
            let path = dir.join("decoded.png");
            fs::write(&path, png).unwrap();
            let url = CFURL::from_file_path(&path).unwrap();
            // SAFETY: valid, retained arguments and no options dictionary.
            let image = unsafe {
                CGImageSource::with_url(&url, None)
                    .unwrap()
                    .image_at_index(0, None)
                    .unwrap()
            };
            let width = CGImage::width(Some(&image));
            let height = CGImage::height(Some(&image));
            let mut rgbx = vec![0u8; width * height * 4];
            // SAFETY: reads an immutable CoreGraphics constant (a static CFString).
            let srgb = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }));
            // SAFETY: `rgbx` holds exactly height rows of width * 4 bytes and outlives
            // the context, which is dropped at the end of this function.
            let context = unsafe {
                CGBitmapContextCreate(
                    rgbx.as_mut_ptr().cast(),
                    width,
                    height,
                    8,
                    width * 4,
                    srgb.as_deref(),
                    CGImageAlphaInfo::NoneSkipLast.0,
                )
            }
            .unwrap();
            let all = CGRect::new(
                CGPoint::new(0.0, 0.0),
                CGSize::new(width as f64, height as f64),
            );
            CGContext::draw_image(Some(&context), all, Some(&image));
            drop(context);
            Pixels {
                width,
                height,
                rgbx,
            }
        }

        /// The share of pixels darker than mid-grey: ink, not paper.
        fn dark_share(&self) -> f64 {
            let dark = self
                .rgbx
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| (u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2])) / 3 < 128)
                .count();
            dark as f64 / (self.width * self.height) as f64
        }
    }

    fn renderer(dir: &TempDir) -> CoreGraphicsRenderer {
        CoreGraphicsRenderer {
            cache_dir: dir.path().join("cache"),
        }
    }

    #[test]
    fn every_page_of_the_sample_scan_renders_at_150_dpi_with_ink_on_it() {
        // A copy of the spike's 2-page synthetic scan: A4 portrait, then A4 landscape.
        let sample = fs::read(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/scanned-pdf/sample-scanned.pdf"),
        )
        .unwrap();
        let dir = TempDir::new().unwrap();
        let renderer = renderer(&dir);

        let page1 = Pixels::decode(&renderer.render_page(&sample, 1).unwrap(), dir.path());
        let page2 = Pixels::decode(&renderer.render_page(&sample, 2).unwrap(), dir.path());

        assert_eq!((page1.width, page1.height), (1240, 1754));
        assert_eq!((page2.width, page2.height), (1754, 1240));
        // A blank render has no dark pixels (see the next test); the sample's text and
        // speckles make about 1.5% of page 1 and 1.0% of page 2 dark.
        for page in [&page1, &page2] {
            let share = page.dark_share();
            assert!(
                share > 0.005,
                "only {share} of the page is dark: blank render?"
            );
        }
        // The temporary PDF and PNG are gone.
        assert_eq!(fs::read_dir(dir.path().join("cache")).unwrap().count(), 0);
    }

    #[test]
    fn an_empty_page_measures_as_blank() {
        // The control for the check above: a page with nothing on it has no ink.
        let dir = TempDir::new().unwrap();
        let png = renderer(&dir)
            .render_page(&save(&mut build_pdf(&[None])), 1)
            .unwrap();
        assert_eq!(Pixels::decode(&png, dir.path()).dark_share(), 0.0);
    }

    #[test]
    fn a_rotated_page_comes_out_upright() {
        use pdf_extract::Object;
        let mut doc = build_pdf(&[Some("Turned on its side")]);
        let page_id = doc.get_pages()[&1];
        doc.get_object_mut(page_id)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Rotate", Object::Integer(90));
        let dir = TempDir::new().unwrap();

        let png = renderer(&dir).render_page(&save(&mut doc), 1).unwrap();

        // An A4 portrait page turned 90 degrees is landscape: 842 x 595 pt at 150 dpi.
        let pixels = Pixels::decode(&png, dir.path());
        assert_eq!((pixels.width, pixels.height), (1754, 1240));
    }

    #[test]
    fn a_locked_pdf_is_an_error_not_a_blank_page() {
        use pdf_extract::{EncryptionState, EncryptionVersion, Permissions};
        let mut doc = build_pdf(&[Some("Secret page")]);
        let version = EncryptionVersion::V2 {
            document: &doc,
            owner_password: "owner",
            user_password: "user",
            key_length: 128,
            permissions: Permissions::all(),
        };
        doc.encrypt(&EncryptionState::try_from(version).unwrap())
            .unwrap();
        let dir = TempDir::new().unwrap();

        let result = renderer(&dir).render_page(&save(&mut doc), 1);

        assert!(matches!(result, Err(RenderError::Locked)));
        assert_eq!(fs::read_dir(dir.path().join("cache")).unwrap().count(), 0);
    }

    #[test]
    fn a_page_past_the_end_is_an_error_not_a_skip() {
        let dir = TempDir::new().unwrap();
        let result = renderer(&dir).render_page(&save(&mut build_pdf(&[None])), 2);
        assert!(matches!(result, Err(RenderError::PageMissing { page: 2 })));
    }

    #[test]
    fn bytes_that_are_not_a_pdf_are_unreadable() {
        let dir = TempDir::new().unwrap();
        let result = renderer(&dir).render_page(b"not a pdf at all", 1);
        assert!(matches!(result, Err(RenderError::Unreadable)));
    }
}
