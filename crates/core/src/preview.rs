//! Pictures of the user's files for the preview column (docs/specs/preview.md): opens a
//! PDF or image and draws one page to plain pixels. Reads only, and writes nothing to disk.

use std::fs::Metadata;
use std::path::Path;

#[cfg(target_os = "macos")]
mod forms;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod signatures;
#[cfg(target_os = "macos")]
mod text;
#[cfg(target_os = "macos")]
mod tick;
#[cfg(target_os = "macos")]
pub use forms::{fill, may_change};
#[cfg(target_os = "macos")]
pub(crate) use forms::{is_choice, is_hidden, string_value, widgets};
#[cfg(target_os = "macos")]
pub use macos::{PreviewFile, guarded};
#[cfg(target_os = "macos")]
pub(crate) use macos::{draw_on_white, notes, pdf_page_size, upright_image};
#[cfg(target_os = "macos")]
pub(crate) use signatures::{draw_signature, is_comment_window, is_signature, shown_notes};
#[cfg(target_os = "macos")]
pub(crate) use text::{area_on_page, kind_of, to_text};

#[cfg(all(test, target_os = "macos"))]
pub(crate) mod form_tests;
#[cfg(all(test, target_os = "macos"))]
mod tests;
#[cfg(all(test, target_os = "macos"))]
pub(crate) mod text_tests;

/// The longest side of a picture. An A4 page this tall takes about 47 MB.
pub const MAX_SIDE_PX: u32 = 4096;

const BYTES_PER_PIXEL: usize = 4;

/// The most matches a search keeps, on one page and in a whole file. One letter can be on a
/// page a million times.
pub const MAX_MATCHES: usize = 5_000;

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

    pub(crate) fn is_usable(self) -> bool {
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

/// A place on a page: shares of its width and height (0 to 1) from the top left, as the
/// reader sees the page before any turn of the view. It stays right at any zoom.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spot {
    pub x: f64,
    pub y: f64,
}

impl Spot {
    /// The same place once the page is turned clockwise by `turns` quarters.
    pub fn turned(self, turns: u8) -> Spot {
        let Spot { x, y } = self;
        match turns % 4 {
            1 => Spot { x: 1.0 - y, y: x },
            2 => Spot {
                x: 1.0 - x,
                y: 1.0 - y,
            },
            3 => Spot { x: y, y: 1.0 - x },
            _ => self,
        }
    }
}

/// A rectangle on a page, in the same shares as [`Spot`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

impl Area {
    /// The same box once the page is turned clockwise by `turns` quarters.
    pub fn turned(self, turns: u8) -> Area {
        let corner = |x, y| Spot { x, y }.turned(turns);
        let a = corner(self.left, self.top);
        let b = corner(self.left + self.width, self.top + self.height);
        Area {
            left: a.x.min(b.x),
            top: a.y.min(b.y),
            width: (a.x - b.x).abs(),
            height: (a.y - b.y).abs(),
        }
    }

    #[cfg(target_os = "macos")]
    fn is_usable(self) -> bool {
        let Area { left, top, .. } = self;
        let has_size = PageSize {
            width: self.width,
            height: self.height,
        };
        left.is_finite() && top.is_finite() && has_size.is_usable()
    }
}

/// A form box: its page and its place among the page's form boxes, both from 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BoxId {
    pub page: usize,
    pub index: usize,
}

/// A form box the user can fill in. No `Debug` here and below, as it holds what the user typed.
#[derive(Clone, PartialEq)]
pub struct FormBox {
    pub id: BoxId,
    /// Boxes with the same one share a value, or are the answers of one question.
    pub field: String,
    pub area: Area,
    pub kind: BoxKind,
}

#[derive(Clone, PartialEq)]
pub enum BoxKind {
    Text {
        value: String,
        many_lines: bool,
        max_length: Option<usize>,
    },
    /// A tick box, or one of several answers where only one can be on.
    Tick { on: bool, can_untick: bool },
    Choice {
        options: Vec<String>,
        chosen: Option<usize>,
    },
}

/// What the user put in a box.
#[derive(Clone, PartialEq, Eq)]
pub enum Value {
    Text(String),
    Tick(bool),
    /// The number of the option, from 0.
    Choice(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the form can't be filled in")]
pub struct CantFill;

/// Selected text and where it is, one area per line. It holds the document's words, so it is
/// never logged and has no `Debug`.
#[derive(Clone, PartialEq)]
pub struct PageText {
    pub text: String,
    pub areas: Vec<Area>,
}

#[derive(Clone, PartialEq)]
pub struct Link {
    pub area: Area,
    pub target: LinkTarget,
}

/// Where a link goes. No `Debug`, as an address can name a person.
#[derive(Clone, PartialEq)]
pub enum LinkTarget {
    /// A page of the same file, from 0.
    Page(usize),
    /// A web or email address, in full.
    Address(String),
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

    pub fn can_draw_notes(&self) -> bool {
        false
    }

    pub fn loses_signature_on_paper(&self) -> bool {
        false
    }

    pub fn text_between(&self, _page: usize, _from: Spot, _to: Spot) -> Option<PageText> {
        None
    }

    pub fn word_at(&self, _page: usize, _spot: Spot) -> Option<PageText> {
        None
    }

    pub fn find(&self, _page: usize, _words: &str) -> Vec<Vec<Area>> {
        Vec::new()
    }

    pub fn links(&self, _page: usize) -> Vec<Link> {
        Vec::new()
    }

    pub fn from_pdf(_bytes: &[u8]) -> Result<PreviewFile, PreviewError> {
        Err(PreviewError::CantShow)
    }

    pub fn form_boxes(&self, _page: usize) -> Vec<FormBox> {
        Vec::new()
    }

    pub fn can_fill(&self) -> bool {
        false
    }
}

#[cfg(not(target_os = "macos"))]
pub fn may_change(_original: &[u8]) -> bool {
    false
}

#[cfg(not(target_os = "macos"))]
pub fn fill(_original: &[u8], _values: &[(BoxId, Value)]) -> Result<Vec<u8>, CantFill> {
    Err(CantFill)
}

/// A text's length as PDF and macOS count it: an emoji is two.
pub fn text_length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// As much of the start of `text` as fits.
pub fn shortened(text: &str, max_length: usize) -> String {
    let mut left = max_length;
    let fits = |letter: &char| {
        let fits = letter.len_utf16() <= left;
        left -= if fits { letter.len_utf16() } else { left };
        fits
    };
    text.chars().take_while(fits).collect()
}

/// The bytes of a PDF the preview may open, for [`fill`].
#[cfg(target_os = "macos")]
pub fn read_pdf(path: &Path) -> Result<Vec<u8>, PreviewError> {
    check_readable(path)?;
    std::fs::read(path).map_err(|_| PreviewError::CantShow)
}

#[cfg(not(target_os = "macos"))]
pub fn read_pdf(_path: &Path) -> Result<Vec<u8>, PreviewError> {
    Err(PreviewError::CantShow)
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
pub(crate) fn size_in_pixels(page: PageSize, width_px: u32) -> Result<(u32, u32), PreviewError> {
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
