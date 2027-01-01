//! macOS's own print panel, as a sheet on the app's window.

use objc2::MainThreadMarker;
use objc2_app_kit::NSPrintPanelOptions;
use objc2_foundation::NSString;

use super::print::{PrintCopy, PrintError};
use crate::app_window::app_window;

/// Opens the panel and returns at once; macOS keeps the copy until it is printed. Must not run
/// inside a GPUI update, as macOS calls GPUI back while the sheet opens.
pub fn show(copy: PrintCopy, title: &str) -> Result<(), PrintError> {
    let main = MainThreadMarker::new().ok_or(PrintError::CantPrint)?;
    let window = app_window(main).ok_or(PrintError::CantPrint)?;
    if window.attachedSheet().is_some() {
        return Ok(());
    }
    // Our code doesn't use the document after this: macOS prints it on a thread of its own.
    let operation = copy.operation(main).ok_or(PrintError::CantPrint)?;
    // The job's name in the print queue, and the name "Save as PDF" suggests.
    operation.setJobTitle(Some(&NSString::from_str(title)));
    let panel = operation.printPanel();
    panel.setOptions(panel.options() | NSPrintPanelOptions::ShowsPaperSize);
    // Otherwise the whole app stops until every page is handed over.
    operation.setCanSpawnSeparateThread(true);
    // SAFETY: with no delegate there is nothing to call back.
    unsafe {
        operation.runOperationModalForWindow_delegate_didRunSelector_contextInfo(
            &window,
            None,
            None,
            std::ptr::null_mut(),
        );
    }
    Ok(())
}
