//! Handing files to the rest of the Mac: showing them in Finder, and putting them on the
//! pasteboard so a paste in Finder or Mail gets the files themselves. Neither changes a file.

use std::path::{Path, PathBuf};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSPasteboard, NSPasteboardWriting, NSWorkspace};
use objc2_foundation::{NSArray, NSString, NSURL};

/// Opens one Finder window with all of `paths` selected.
pub fn reveal(paths: &[PathBuf]) {
    let urls = file_urls(paths);
    if urls.is_empty() {
        return;
    }
    NSWorkspace::sharedWorkspace()
        .activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&urls));
}

/// Replaces the pasteboard with `paths` as files, the way Finder's ⌘C does.
pub fn put_on_pasteboard(paths: &[PathBuf]) {
    let urls: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = file_urls(paths)
        .into_iter()
        .map(ProtocolObject::from_retained)
        .collect();
    if urls.is_empty() {
        return;
    }
    let pasteboard = NSPasteboard::generalPasteboard();
    pasteboard.clearContents();
    pasteboard.writeObjects(&NSArray::from_retained_slice(&urls));
}

/// Empties the pasteboard, so a paste in Finder after ⌘X in the list does nothing.
pub fn clear_pasteboard() {
    NSPasteboard::generalPasteboard().clearContents();
}

/// The text Copy Path puts on the pasteboard: one full path a line.
pub fn path_text(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.to_string_lossy())
        .collect::<Vec<_>>()
        .join("\n")
}

fn file_urls(paths: &[PathBuf]) -> Vec<Retained<NSURL>> {
    paths.iter().filter_map(|path| file_url(path)).collect()
}

/// A path that is not plain text can't be named to AppKit; it is left out.
fn file_url(path: &Path) -> Option<Retained<NSURL>> {
    let text = NSString::from_str(path.to_str()?);
    Some(NSURL::fileURLWithPath(&text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_path_gives_one_full_path_a_line() {
        let paths = [
            PathBuf::from("/docs/passport.pdf"),
            PathBuf::from("/docs/visa"),
        ];
        assert_eq!(path_text(&paths), "/docs/passport.pdf\n/docs/visa");
    }

    #[test]
    fn each_plain_text_path_becomes_a_file_url() {
        let urls = file_urls(&[PathBuf::from("/docs/passport.pdf")]);
        assert_eq!(urls.len(), 1);
        assert!(urls[0].isFileURL());
    }
}
