//! Quit in the Dock's menu, and logging out or shutting down. macOS sends these as an event of
//! their own, which would close the app without asking about a form that is not saved.

use async_channel::Sender;
use gpui_kit::App;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{AnyThread, DefinedClass, class, define_class, msg_send, sel};

use crate::keymap::Quit;

/// Apple's names for the event, `aevt` and `quit`, as numbers.
const CORE_EVENT: u32 = u32::from_be_bytes(*b"aevt");
const QUIT_EVENT: u32 = u32::from_be_bytes(*b"quit");

define_class!(
    // SAFETY: a plain NSObject with no rules for its subclasses, and no `Drop`.
    #[unsafe(super(NSObject))]
    #[ivars = Sender<()>]
    struct QuitListener;

    impl QuitListener {
        #[unsafe(method(quitAsked:withReply:))]
        fn quit_asked(&self, _event: &AnyObject, _reply: &AnyObject) {
            // Fails only if the app is closing already.
            let _ = self.ivars().try_send(());
        }
    }
);

impl QuitListener {
    fn new(asked: Sender<()>) -> Retained<QuitListener> {
        let this = QuitListener::alloc().set_ivars(asked);
        // SAFETY: NSObject's plain `init`.
        unsafe { msg_send![super(this), init] }
    }
}

/// Makes these do the same as ⌘Q. Called once the app runs, as macOS sets its own handler
/// while the app starts.
pub fn listen(cx: &mut App) {
    let (asked, quit) = async_channel::unbounded();
    let listener = QuitListener::new(asked);
    // SAFETY: the method takes the two objects macOS passes, and the task below keeps the
    // listener for as long as the app runs, as the manager does not.
    unsafe {
        let manager: Retained<AnyObject> =
            msg_send![class!(NSAppleEventManager), sharedAppleEventManager];
        let _: () = msg_send![
            &*manager,
            setEventHandler: &*listener,
            andSelector: sel!(quitAsked:withReply:),
            forEventClass: CORE_EVENT,
            andEventID: QUIT_EVENT,
        ];
    }
    cx.spawn(async move |cx| {
        let _listener = listener;
        while quit.recv().await.is_ok() {
            cx.update(|cx| cx.dispatch_action(&Quit));
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_event_reaches_the_app() {
        let (asked, quit) = async_channel::unbounded();
        let listener = QuitListener::new(asked);
        let event = NSObject::new();
        // SAFETY: the method takes two objects and looks at neither.
        let _: () = unsafe { msg_send![&*listener, quitAsked: &*event, withReply: &*event] };
        assert_eq!(quit.try_recv(), Ok(()));
    }
}
