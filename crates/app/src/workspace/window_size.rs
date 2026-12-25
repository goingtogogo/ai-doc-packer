//! The window gets wider when the preview opens and goes back when it closes
//! (docs/specs/preview.md, section 4). Its height never changes.

use gpui_kit::Context;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSApplication, NSWindow, NSWindowStyleMask};
use objc2_foundation::NSRect;

use super::Workspace;
use crate::theme::tokens;

/// The left edge and the width of a window or a screen.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Span {
    left: f64,
    width: f64,
}

/// The window before and after the preview widened it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Widened {
    before: Span,
    after: Span,
}

impl Workspace {
    /// Called when the preview opens or closes.
    pub(super) fn fit_window_to_preview(&mut self, cx: &mut Context<Self>) {
        // In its own task: macOS calls GPUI back while it resizes, which fails inside an update.
        cx.spawn(async move |this, cx| {
            let Some(window) = main_window() else {
                return;
            };
            let frame = this.update(cx, |workspace, cx| {
                let open = workspace.preview.read(cx).is_open();
                next_frame(&window, open, &mut workspace.widened)
            });
            if let Ok(Some(frame)) = frame {
                window.setFrame_display(frame, true);
            }
        })
        .detach();
    }
}

fn main_window() -> Option<Retained<NSWindow>> {
    NSApplication::sharedApplication(MainThreadMarker::new()?).mainWindow()
}

/// The window's new frame; `None` if it should stay as it is.
fn next_frame(window: &NSWindow, open: bool, widened: &mut Option<Widened>) -> Option<NSRect> {
    let last = widened.take();
    if window.styleMask().contains(NSWindowStyleMask::FullScreen) {
        return None;
    }
    let mut frame = window.frame();
    let now = span(frame);
    let next = if open {
        let screen = span(window.screen()?.visibleFrame());
        let wanted = f64::from(tokens().layout.window_width_with_preview);
        let after = widen(now, screen, wanted)?;
        *widened = Some(Widened { before: now, after });
        after
    } else {
        put_back(now, last?)?
    };
    frame.origin.x = next.left;
    frame.size.width = next.width;
    Some(frame)
}

fn span(frame: NSRect) -> Span {
    Span {
        left: frame.origin.x,
        width: frame.size.width,
    }
}

/// Grows to the right, and moves left only by what the screen's right edge leaves out.
fn widen(now: Span, screen: Span, wanted: f64) -> Option<Span> {
    let width = wanted.min(screen.width);
    if now.width >= width {
        return None;
    }
    let left = now.left.min(screen.left + screen.width - width);
    Some(Span { left, width })
}

/// `None` if the user resized the window since. If they only moved it, it stays there.
fn put_back(now: Span, widened: Widened) -> Option<Span> {
    let same = |a: f64, b: f64| (a - b).abs() < 1.0;
    if !same(now.width, widened.after.width) {
        return None;
    }
    let left = if same(now.left, widened.after.left) {
        widened.before.left
    } else {
        now.left
    };
    Some(Span {
        left,
        width: widened.before.width,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(left: f64, width: f64) -> Span {
        Span { left, width }
    }

    #[test]
    fn it_grows_to_the_right_when_there_is_room() {
        assert_eq!(
            widen(at(100.0, 1040.0), at(0.0, 2000.0), 1340.0),
            Some(at(100.0, 1340.0))
        );
    }

    #[test]
    fn it_moves_left_only_as_far_as_the_screen_edge_needs() {
        assert_eq!(
            widen(at(200.0, 1040.0), at(0.0, 1400.0), 1340.0),
            Some(at(60.0, 1340.0))
        );
        // The same on a second screen, to the right of the first.
        assert_eq!(
            widen(at(2200.0, 1040.0), at(2000.0, 1400.0), 1340.0),
            Some(at(2060.0, 1340.0))
        );
    }

    #[test]
    fn it_never_gets_wider_than_the_screen() {
        assert_eq!(
            widen(at(80.0, 1040.0), at(0.0, 1200.0), 1340.0),
            Some(at(0.0, 1200.0))
        );
    }

    #[test]
    fn a_window_that_is_wide_enough_stays_as_it_is() {
        assert_eq!(widen(at(0.0, 1340.0), at(0.0, 2000.0), 1340.0), None);
        assert_eq!(widen(at(0.0, 1200.0), at(0.0, 1200.0), 1340.0), None);
    }

    #[test]
    fn closing_puts_the_old_width_and_place_back() {
        let widened = Widened {
            before: at(200.0, 1040.0),
            after: at(60.0, 1340.0),
        };
        assert_eq!(put_back(at(60.0, 1340.0), widened), Some(at(200.0, 1040.0)));
        // Moved by the user: only the width goes back.
        assert_eq!(put_back(at(30.0, 1340.0), widened), Some(at(30.0, 1040.0)));
        // Resized by the user: nothing does.
        assert_eq!(put_back(at(60.0, 1300.0), widened), None);
    }
}
