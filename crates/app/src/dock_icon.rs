//! The app's logo in the Dock. A built app gets it from its bundle; `cargo run` has no
//! bundle, so the app sets it itself when it starts.

use objc2::AllocAnyThread as _;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSImage};
use objc2_foundation::NSData;

/// The logo as a 512 px PNG, rendered from `assets/icon.svg` (see `assets/README.md`).
const DOCK_ICON: &[u8] = include_bytes!("../assets/dock-icon.png");

/// Shows the logo in the Dock. Does nothing off the main thread or if the PNG won't load.
pub fn set() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(image) = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(DOCK_ICON))
    else {
        return;
    };
    // SAFETY: a plain AppKit setter, called on the main thread with a live image.
    unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&image)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_icon_is_a_square_png() {
        assert_eq!(&DOCK_ICON[1..4], b"PNG");
        let width =
            u32::from_be_bytes([DOCK_ICON[16], DOCK_ICON[17], DOCK_ICON[18], DOCK_ICON[19]]);
        let height =
            u32::from_be_bytes([DOCK_ICON[20], DOCK_ICON[21], DOCK_ICON[22], DOCK_ICON[23]]);
        assert_eq!((width, height), (512, 512));
    }
}
