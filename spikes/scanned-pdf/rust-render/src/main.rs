//! Spike #39: render every page of a PDF to PNG from Rust, with macOS's own CoreGraphics
//! and ImageIO (through the objc2 binding crates). No pdfium, nothing bundled.
//!
//! Run: cargo run --release -- <in.pdf> <out-dir> [dpi=150]
//!
//! This mirrors `../render.swift`, so the two can be compared page for page. It is spike
//! code: `unwrap`/`expect` are fine here, but not in `crates/core`.

use std::path::{Path, PathBuf};
use std::ptr;
use std::time::Instant;

use objc2_core_foundation::{CFString, CFURL, CGFloat, CGRect};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGContext, CGImageAlphaInfo,
    CGInterpolationQuality, CGPDFBox, CGPDFDocument, CGPDFPage, kCGColorSpaceSRGB,
};
use objc2_image_io::CGImageDestination;

/// Why a page could not be rendered. In `core` this would be a `thiserror` enum.
#[derive(Debug)]
enum RenderError {
    NotAPdf,
    Locked,
    Bitmap,
    WritePng,
}

fn render_pdf(input: &Path, out_dir: &Path, dpi: f64) -> Result<Vec<PathBuf>, RenderError> {
    let url = CFURL::from_file_path(input).ok_or(RenderError::NotAPdf)?;
    let doc = CGPDFDocument::with_url(Some(&url)).ok_or(RenderError::NotAPdf)?;
    // A password-protected PDF opens but cannot be drawn. sips draws a blank page here and
    // reports success, so we must check this ourselves.
    if !CGPDFDocument::is_unlocked(Some(&doc)) {
        return Err(RenderError::Locked);
    }

    let mut written = Vec::new();
    // PDF page numbers start at 1.
    for n in 1..=CGPDFDocument::number_of_pages(Some(&doc)) {
        let started = Instant::now();
        let Some(page) = CGPDFDocument::page(Some(&doc), n) else {
            continue;
        };
        let out = out_dir.join(format!("page-{n:03}.png"));
        let (w, h) = render_page(&page, dpi, &out)?;
        println!("page={n} png={w}x{h} ms={}", started.elapsed().as_millis());
        written.push(out);
    }
    Ok(written)
}

/// Draws one page into an RGB bitmap at `dpi` and saves it as PNG. Returns the pixel size.
fn render_page(page: &CGPDFPage, dpi: f64, out: &Path) -> Result<(usize, usize), RenderError> {
    // The crop box is what a viewer shows. /Rotate 90 or 270 turns the page on its side,
    // so swap width and height to get an upright image.
    let crop = CGPDFPage::box_rect(Some(page), CGPDFBox::CropBox);
    let upright = CGPDFPage::rotation_angle(Some(page)) % 180 == 0;
    let (w_pt, h_pt) = if upright {
        (crop.size.width, crop.size.height)
    } else {
        (crop.size.height, crop.size.width)
    };
    let scale = dpi / 72.0;
    let w_px = (w_pt * scale).round() as usize;
    let h_px = (h_pt * scale).round() as usize;

    let srgb = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }));
    // SAFETY: a null data pointer asks CoreGraphics to allocate and own the pixel buffer.
    let ctx = unsafe {
        CGBitmapContextCreate(
            ptr::null_mut(),
            w_px,
            h_px,
            8,
            0,
            srgb.as_deref(),
            CGImageAlphaInfo::NoneSkipLast.0,
        )
    }
    .ok_or(RenderError::Bitmap)?;

    // PDF pages can be transparent: paint white first, or the PNG gets a black background.
    CGContext::set_rgb_fill_color(Some(&ctx), 1.0, 1.0, 1.0, 1.0);
    CGContext::fill_rect(Some(&ctx), rect(0.0, 0.0, w_px as CGFloat, h_px as CGFloat));
    CGContext::set_interpolation_quality(Some(&ctx), CGInterpolationQuality::High);
    CGContext::scale_ctm(Some(&ctx), scale, scale);
    // The drawing transform applies /Rotate and moves the crop box to the origin.
    let transform = CGPDFPage::drawing_transform(
        Some(page),
        CGPDFBox::CropBox,
        rect(0.0, 0.0, w_pt, h_pt),
        0,
        true,
    );
    CGContext::concat_ctm(Some(&ctx), transform);
    CGContext::draw_pdf_page(Some(&ctx), Some(page));

    let image = CGBitmapContextCreateImage(Some(&ctx)).ok_or(RenderError::Bitmap)?;
    let url = CFURL::from_file_path(out).ok_or(RenderError::WritePng)?;
    let png = CFString::from_static_str("public.png");
    // SAFETY: plain ImageIO calls with valid, retained arguments; no options dictionary.
    let saved = unsafe {
        match CGImageDestination::with_url(&url, &png, 1, None) {
            Some(dest) => {
                dest.add_image(&image, None);
                dest.finalize()
            }
            None => false,
        }
    };
    if !saved {
        return Err(RenderError::WritePng);
    }
    Ok((w_px, h_px))
}

fn rect(x: CGFloat, y: CGFloat, w: CGFloat, h: CGFloat) -> CGRect {
    CGRect::new(
        objc2_core_foundation::CGPoint::new(x, y),
        objc2_core_foundation::CGSize::new(w, h),
    )
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: rust-render <in.pdf> <out-dir> [dpi=150]");
        std::process::exit(2);
    }
    let dpi: f64 = args
        .get(3)
        .map_or(150.0, |d| d.parse().expect("dpi must be a number"));
    let out_dir = PathBuf::from(&args[2]);
    std::fs::create_dir_all(&out_dir).expect("cannot create out dir");
    let started = Instant::now();
    match render_pdf(Path::new(&args[1]), &out_dir, dpi) {
        Ok(pages) => println!(
            "ok pages={} total_ms={}",
            pages.len(),
            started.elapsed().as_millis()
        ),
        Err(e) => {
            println!("ERROR {e:?}");
            std::process::exit(1);
        }
    }
}
