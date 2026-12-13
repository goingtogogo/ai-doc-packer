//! The Quick Look preview of one file, shown by macOS's `qlmanage -p` (spec §6).
//! Read only: it opens the file for viewing and nothing else.

use std::path::Path;
use std::process::{Child, Command, Stdio};

use objc2_core_foundation::{CFDictionary, CFNumber, CFString, CFType};
use objc2_core_graphics::{
    CGWindowListCopyWindowInfo, CGWindowListOption, kCGNullWindowID, kCGWindowOwnerPID,
};

/// At most one preview window, so a second Space or double-click never stacks them.
#[derive(Default)]
pub struct QuickLook {
    child: Option<Child>,
}

impl QuickLook {
    /// True while the preview window is on screen. The user may have shut it
    /// themselves; then the process is stopped, so the next Space opens a new preview.
    pub fn is_open(&mut self) -> bool {
        let Some(child) = self.child.as_mut() else {
            return false;
        };
        let running = matches!(child.try_wait(), Ok(None));
        if running && has_window_on_screen(child.id()) {
            return true;
        }
        self.close();
        false
    }

    /// Shows `path`, replacing any preview already open.
    pub fn open(&mut self, path: &Path) {
        self.close();
        // `qlmanage` logs to stderr; silence it so file names never reach a log.
        let spawned = Command::new("/usr/bin/qlmanage")
            .arg("-p")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        // A failed preview is not worth a dialog; the error would name the file, so drop it.
        self.child = spawned.ok();
    }

    pub fn close(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            // Reap it, or it stays a zombie process until the app quits.
            let _ = child.wait();
        }
    }
}

impl Drop for QuickLook {
    fn drop(&mut self) {
        self.close();
    }
}

/// Whether process `pid` shows a window. Reading owner ids needs no Screen
/// Recording permission (only window titles do).
fn has_window_on_screen(pid: u32) -> bool {
    let options =
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let Some(windows) = CGWindowListCopyWindowInfo(options, kCGNullWindowID) else {
        return false;
    };
    // SAFETY: Core Graphics documents each entry as a dictionary keyed by strings,
    // and `kCGWindowOwnerPID` is a constant it defines.
    let (windows, owner_key) = unsafe {
        (
            windows.cast_unchecked::<CFDictionary<CFString, CFType>>(),
            kCGWindowOwnerPID,
        )
    };
    (0..windows.len())
        .filter_map(|ix| windows.get(ix))
        .filter_map(|window| window.get(owner_key))
        .filter_map(|owner| owner.downcast_ref::<CFNumber>().and_then(|n| n.as_i64()))
        .any(|owner| owner == i64::from(pid))
}

/// What a click on a list line does. GPUI calls the handler once per click, so a
/// double-click arrives as a click with count 1, then one with count 2.
#[derive(Debug, PartialEq, Eq)]
pub enum RowClick {
    ToggleFolder,
    Select,
    Preview,
}

pub fn on_row_click(is_folder: bool, click_count: usize) -> RowClick {
    if is_folder {
        RowClick::ToggleFolder
    } else if click_count >= 2 {
        RowClick::Preview
    } else {
        RowClick::Select
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_double_click_on_a_file_previews_it() {
        assert_eq!(on_row_click(false, 2), RowClick::Preview);
    }

    #[test]
    fn a_single_click_on_a_file_only_selects_it() {
        assert_eq!(on_row_click(false, 1), RowClick::Select);
    }

    #[test]
    fn clicks_on_a_folder_still_toggle_it() {
        assert_eq!(on_row_click(true, 1), RowClick::ToggleFolder);
        assert_eq!(on_row_click(true, 2), RowClick::ToggleFolder);
    }

    #[test]
    fn a_process_with_no_window_is_not_an_open_preview() {
        let mut quick_look = QuickLook {
            child: Command::new("/bin/sleep").arg("30").spawn().ok(),
        };
        assert!(!quick_look.is_open());
        // It was stopped, so the next Space starts afresh instead of killing it.
        assert!(quick_look.child.is_none());
    }

    #[test]
    fn nothing_is_open_until_a_preview_is_shown() {
        let mut quick_look = QuickLook::default();
        assert!(!quick_look.is_open());
        quick_look.close();
        assert!(!quick_look.is_open());
    }
}
