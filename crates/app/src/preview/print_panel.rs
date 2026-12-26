//! macOS's own print panel, as a sheet on the app's window.

use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSPrintInfo, NSPrintPanelOptions};
use objc2_foundation::{NSCopying as _, NSString};
use objc2_pdf_kit::PDFPrintScalingMode;

use super::print::{PrintCopy, PrintError};

/// Opens the panel and returns at once; macOS keeps the copy until it is printed. Must not run
/// inside a GPUI update, as macOS calls GPUI back while the sheet opens.
pub fn show(copy: PrintCopy, title: &str) -> Result<(), PrintError> {
    let main = MainThreadMarker::new().ok_or(PrintError::CantPrint)?;
    let app = NSApplication::sharedApplication(main);
    // There is no main window while another app is in front.
    let any_window = || {
        let mut windows = app.windows().into_iter();
        windows.find(|window| window.canBecomeMainWindow())
    };
    let window = app
        .mainWindow()
        .or_else(any_window)
        .ok_or(PrintError::CantPrint)?;
    if window.attachedSheet().is_some() {
        return Ok(());
    }
    let info = NSPrintInfo::sharedPrintInfo().copy();
    // SAFETY: this is the main thread, and our code doesn't use the document after this call.
    // macOS then prints it on a thread of its own.
    let operation = unsafe {
        copy.document()
            .printOperationForPrintInfo_scalingMode_autoRotate(
                Some(&info),
                PDFPrintScalingMode::PageScaleDownToFit,
                true,
                main,
            )
    }
    .ok_or(PrintError::CantPrint)?;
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
