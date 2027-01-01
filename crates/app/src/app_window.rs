//! The app's one window, as macOS knows it.

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSApplication, NSWindow};

pub fn app_window(main: MainThreadMarker) -> Option<Retained<NSWindow>> {
    let app = NSApplication::sharedApplication(main);
    // There is no main window while another app is in front.
    let any_window = || {
        let mut windows = app.windows().into_iter();
        windows.find(|window| window.canBecomeMainWindow())
    };
    app.mainWindow().or_else(any_window)
}
