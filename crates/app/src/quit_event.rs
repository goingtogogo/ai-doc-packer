//! Quit in the Dock's menu, and logging out or shutting down. macOS sends these as an event of
//! their own, which would close the app without asking about a form that is not saved.

use async_channel::Sender;
use gpui_kit::{App, Global};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send, sel};
use objc2_foundation::{
    NSAppleEventDescriptor, NSAppleEventManager, NSAppleEventManagerSuspensionID,
};

use crate::keymap::Quit;

/// Apple's names for the event, `aevt` and `quit`, as numbers.
const CORE_EVENT: u32 = u32::from_be_bytes(*b"aevt");
const QUIT_EVENT: u32 = u32::from_be_bytes(*b"quit");
/// An answer's error number, and the one for "the user cancelled".
const ERROR_NUMBER: u32 = u32::from_be_bytes(*b"errn");
const USER_CANCELLED: i32 = -128;

/// The events macOS still waits for an answer to. The app's end is the answer to the others.
#[derive(Default)]
struct Unanswered(Vec<NSAppleEventManagerSuspensionID>);

impl Global for Unanswered {}

define_class!(
    // SAFETY: a plain NSObject with no rules for its subclasses, and no `Drop`.
    #[unsafe(super(NSObject))]
    #[ivars = Sender<NSAppleEventManagerSuspensionID>]
    struct QuitListener;

    impl QuitListener {
        #[unsafe(method(quitAsked:withReply:))]
        fn quit_asked(&self, _event: &AnyObject, _reply: &AnyObject) {
            // The answer has to wait for the user's.
            let event = NSAppleEventManager::sharedAppleEventManager().suspendCurrentAppleEvent();
            // Fails only if the app is closing already.
            let _ = self.ivars().try_send(event);
        }
    }
);

impl QuitListener {
    fn new(asked: Sender<NSAppleEventManagerSuspensionID>) -> Retained<QuitListener> {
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
        let _: () = msg_send![
            &*NSAppleEventManager::sharedAppleEventManager(),
            setEventHandler: &*listener,
            andSelector: sel!(quitAsked:withReply:),
            forEventClass: CORE_EVENT,
            andEventID: QUIT_EVENT,
        ];
    }
    cx.spawn(async move |cx| {
        let _listener = listener;
        while let Ok(event) = quit.recv().await {
            cx.update(|cx| {
                cx.default_global::<Unanswered>().0.push(event);
                cx.dispatch_action(&Quit);
            });
        }
    })
    .detach();
}

/// The user stays. Without this answer macOS waits for the app, then says it blocked logging out.
pub fn cancel(cx: &mut App) {
    let events = std::mem::take(&mut cx.default_global::<Unanswered>().0);
    let manager = NSAppleEventManager::sharedAppleEventManager();
    let cancelled = NSAppleEventDescriptor::descriptorWithInt32(USER_CANCELLED);
    // Null if there was no event to wait with.
    for event in events.into_iter().filter(|event| !event.is_null()) {
        // SAFETY: the manager made this id, and it is used up here once.
        unsafe {
            let answer = manager.replyAppleEventForSuspensionID(event);
            let _: () = msg_send![
                &*answer,
                setParamDescriptor: &*cancelled,
                forKeyword: ERROR_NUMBER,
            ];
            manager.resumeWithSuspensionID(event);
        }
    }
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
        assert!(quit.try_recv().is_ok());
    }
}
