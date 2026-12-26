//! Pictures of the user's files for the preview column (docs/specs/preview.md): opens a
//! PDF or image and draws one page to plain pixels. Reads only, and writes nothing to disk.

use std::fs::Metadata;
use std::path::Path;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::PreviewFile;

#[cfg(all(test, target_os = "macos"))]
mod tests;

/// The longest side of a picture. An A4 page this tall takes about 47 MB.
pub const MAX_SIDE_PX: u32 = 4096;

const BYTES_PER_PIXEL: usize = 4;

/// Why there is nothing to draw. No variant holds a path or text, so all are safe to log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PreviewError {
    #[error("the PDF is locked with a password")]
    Locked,
    /// Broken, empty, moved, deleted, or still in iCloud only.
    #[error("the file can't be shown")]
    CantShow,
}

/// A page's size as the reader sees it, turned upright: points for a PDF, pixels for an image.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageSize {
    pub width: f64,
    pub height: f64,
}

/// A4, for a page whose size can't be read. It keeps its place, so later pages keep their number.
pub const FALLBACK_SIZE: PageSize = PageSize {
    width: 595.0,
    height: 842.0,
};

impl PageSize {
    /// The size after `turns` quarter turns.
    pub fn turned(self, turns: u8) -> PageSize {
        if turns.is_multiple_of(2) {
            return self;
        }
        PageSize {
            width: self.height,
            height: self.width,
        }
    }

    /// The memory this page takes when drawn `width_px` wide.
    pub fn drawn_bytes(self, width_px: u32) -> usize {
        size_in_pixels(self, width_px).map_or(0, |(width, height)| {
            width as usize * height as usize * BYTES_PER_PIXEL
        })
    }

    fn is_usable(self) -> bool {
        let usable = |side: f64| side.is_finite() && side > 0.0;
        usable(self.width) && usable(self.height)
    }
}

/// A drawn page: 4 bytes per pixel (blue, green, red, alpha), rows from the top, no padding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// No drawing off macOS, so core still builds there and every file is `CantShow`.
#[cfg(not(target_os = "macos"))]
pub struct PreviewFile;

#[cfg(not(target_os = "macos"))]
impl PreviewFile {
    pub fn open(_path: &Path) -> Result<PreviewFile, PreviewError> {
        Err(PreviewError::CantShow)
    }

    pub fn page_sizes(&self) -> Vec<PageSize> {
        Vec::new()
    }

    pub fn draw(&self, _page: usize, _width_px: u32, _turns: u8) -> Result<Pixels, PreviewError> {
        Err(PreviewError::CantShow)
    }
}

/// Refuses links, empty files and iCloud files that are not on this Mac: opening one of
/// those could start a download.
#[cfg(target_os = "macos")]
fn check_readable(path: &Path) -> Result<(), PreviewError> {
    let metadata = std::fs::symlink_metadata(path).map_err(|_| PreviewError::CantShow)?;
    if may_open(
        metadata.is_file(),
        metadata.len(),
        in_icloud_only(&metadata),
    ) {
        Ok(())
    } else {
        Err(PreviewError::CantShow)
    }
}

#[cfg(target_os = "macos")]
fn may_open(is_file: bool, length: u64, in_icloud_only: bool) -> bool {
    is_file && length > 0 && !in_icloud_only
}

/// True while the file's contents are only in iCloud, not on this Mac.
#[cfg(target_os = "macos")]
pub fn in_icloud_only(metadata: &Metadata) -> bool {
    use std::os::macos::fs::MetadataExt as _;
    has_icloud_flag(metadata.st_flags())
}

#[cfg(not(target_os = "macos"))]
pub fn in_icloud_only(_metadata: &Metadata) -> bool {
    false
}

/// `SF_DATALESS` from macOS's `sys/stat.h`.
#[cfg(target_os = "macos")]
fn has_icloud_flag(flags: u32) -> bool {
    const SF_DATALESS: u32 = 0x4000_0000;
    flags & SF_DATALESS != 0
}

/// The pixels for a page `width_px` wide, made smaller if either side would pass the limit.
fn size_in_pixels(page: PageSize, width_px: u32) -> Result<(u32, u32), PreviewError> {
    if !page.is_usable() {
        return Err(PreviewError::CantShow);
    }
    let limit = f64::from(MAX_SIDE_PX);
    let scale = (f64::from(width_px) / page.width)
        .min(limit / page.width)
        .min(limit / page.height);
    let pixels = |side: f64| ((side * scale).round() as u32).max(1);
    Ok((pixels(page.width), pixels(page.height)))
}
