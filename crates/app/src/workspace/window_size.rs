//! The window gets wider while the preview and the chat (or Settings) are both open, and goes
//! back when one of them closes (docs/specs/preview.md, section 4). Its height never changes.

use std::time::Duration;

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

/// The window before and after the third column widened it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Widened {
    before: Span,
    after: Span,
}

/// After the last size change, macOS has finished leaving full screen.
const SETTLED: Duration = Duration::from_secs(1);

impl Workspace {
    /// The window moved or changed size. If a column was closed in full screen, the old
    /// width is still waiting to be put back.
    pub(super) fn window_changed(&mut self, cx: &mut Context<Self>) {
        if self.widened.is_none() || self.has_three_columns(cx) {
            return;
        }
        // Each change starts the wait again: the frame moves while full screen ends.
        self._window_settles = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLED).await;
            let _ = this.update(cx, |workspace, cx| workspace.fit_window_to_columns(cx));
        });
    }

    pub(super) fn has_three_columns(&self, cx: &Context<Self>) -> bool {
        self.side_open() && self.preview.read(cx).is_open()
    }

    /// Called when the preview, the chat or Settings opens or closes.
    pub(super) fn fit_window_to_columns(&mut self, cx: &mut Context<Self>) {
        // In its own task: macOS calls GPUI back while it resizes, which fails inside an update.
        cx.spawn(async move |this, cx| {
            let Some(window) = main_window() else {
                return;
            };
            let frame = this.update(cx, |workspace, cx| {
                let three_columns = workspace.has_three_columns(cx);
                let screen = span(window.screen()?.visibleFrame());
                let mut frame = window.frame();
                let next = next_size(Now {
                    window: span(frame),
                    screen,
                    three_columns,
                    full_screen: window.styleMask().contains(NSWindowStyleMask::FullScreen),
                    widened: workspace.widened,
                });
                workspace.widened = next.widened;
                let span = next.window?;
                frame.origin.x = span.left;
                frame.size.width = span.width;
                Some(frame)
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

/// What the window's size depends on.
#[derive(Debug, Clone, Copy)]
struct Now {
    window: Span,
    screen: Span,
    /// The preview is open beside the chat or Settings.
    three_columns: bool,
    full_screen: bool,
    widened: Option<Widened>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Next {
    /// `None` if the window should stay as it is.
    window: Option<Span>,
    widened: Option<Widened>,
}

fn next_size(now: Now) -> Next {
    let stay = Next {
        window: None,
        widened: now.widened,
    };
    if now.full_screen {
        return stay;
    }
    match (now.three_columns, now.widened) {
        // Closed and opened again in full screen: still as wide as it made the window.
        (true, Some(_)) => stay,
        (true, None) => {
            let wanted = f64::from(tokens().layout.window_width_with_preview);
            let after = widen(now.window, now.screen, wanted);
            Next {
                window: after,
                widened: after.map(|after| Widened {
                    before: now.window,
                    after,
                }),
            }
        }
        (false, widened) => Next {
            window: widened.and_then(|widened| put_back(now.window, widened)),
            widened: None,
        },
    }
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

    const SMALL: Span = Span {
        left: 200.0,
        width: 1040.0,
    };
    const WIDE: Span = Span {
        left: 200.0,
        width: 1340.0,
    };
    const SCREEN: Span = Span {
        left: 0.0,
        width: 2000.0,
    };

    fn step(
        window: Span,
        three_columns: bool,
        full_screen: bool,
        widened: Option<Widened>,
    ) -> Next {
        next_size(Now {
            window,
            screen: SCREEN,
            three_columns,
            full_screen,
            widened,
        })
    }

    #[test]
    fn opening_widens_and_closing_puts_the_width_back() {
        let opened = step(SMALL, true, false, None);
        assert_eq!(opened.window, Some(WIDE));
        let closed = step(WIDE, false, false, opened.widened);
        assert_eq!((closed.window, closed.widened), (Some(SMALL), None));
    }

    #[test]
    fn a_preview_closed_in_full_screen_gives_the_width_back_afterwards() {
        let opened = step(SMALL, true, false, None);
        let closed = step(SCREEN, false, true, opened.widened);
        assert_eq!((closed.window, closed.widened), (None, opened.widened));

        let left = step(WIDE, false, false, closed.widened);
        assert_eq!((left.window, left.widened), (Some(SMALL), None));
    }

    #[test]
    fn a_preview_opened_again_in_full_screen_still_remembers_the_width() {
        let opened = step(SMALL, true, false, None);
        let closed = step(SCREEN, false, true, opened.widened);
        let again = step(SCREEN, true, true, closed.widened);
        let left = step(WIDE, true, false, again.widened);
        assert_eq!((left.window, left.widened), (None, opened.widened));
        assert_eq!(step(WIDE, false, false, left.widened).window, Some(SMALL));
    }

    #[test]
    fn a_preview_opened_in_full_screen_changes_nothing() {
        let opened = step(SCREEN, true, true, None);
        assert_eq!((opened.window, opened.widened), (None, None));
        assert_eq!(step(SMALL, false, false, opened.widened).window, None);
    }
}
