//! The API key's text box and the Keychain calls behind it, for Settings and the onboarding.
//! The key itself is never kept here, shown or logged.

use doc_packer_core::provider::{ApiKey, KeyError};
use gpui_kit::component::input::InputState;
use gpui_kit::{App, AppContext as _, Context, Entity, EventEmitter, Focusable as _, Task, Window};

#[cfg(not(test))]
use doc_packer_core::provider::KeychainKeySource as Keychain;
/// Tests use one in memory, so none can read or write the user's Keychain.
#[cfg(test)]
pub use fake_keychain::FakeKeychain as Keychain;

/// A new key is in Keychain.
pub struct KeySaved;

/// What is known about the key, in the words Settings shows. Never the key.
enum KeyState {
    /// A Keychain call is running; the next one waits for it.
    Asking,
    Stored(String),
    /// Just saved, but so short that it may have been cut off when copied.
    StoredShort(String),
    NotStored(&'static str),
    Problem(String),
}

pub struct KeyField {
    pub input: Entity<InputState>,
    keychain: Keychain,
    state: KeyState,
    _task: Task<()>,
}

impl EventEmitter<KeySaved> for KeyField {}

impl KeyField {
    pub fn new(placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(placeholder)
        });
        KeyField {
            input,
            keychain: keychain(),
            state: KeyState::NotStored(""),
            _task: Task::ready(()),
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(self.state, KeyState::Asking)
    }

    pub fn is_stored(&self) -> bool {
        matches!(self.state, KeyState::Stored(_) | KeyState::StoredShort(_))
    }

    /// The key just saved may not be whole.
    pub fn warning(&self) -> Option<&str> {
        match &self.state {
            KeyState::StoredShort(text) => Some(text),
            _ => None,
        }
    }

    pub fn is_empty(&self, cx: &App) -> bool {
        self.input.read(cx).value().is_empty()
    }

    /// Why the last paste or Keychain call did not work.
    pub fn problem(&self) -> Option<&str> {
        match &self.state {
            KeyState::Problem(text) => Some(text),
            _ => None,
        }
    }

    /// The line under the box in Settings.
    pub fn text(&self) -> String {
        match &self.state {
            KeyState::Asking => "Asking Keychain…".to_string(),
            KeyState::NotStored(text) => text.to_string(),
            KeyState::Stored(text) | KeyState::StoredShort(text) | KeyState::Problem(text) => {
                text.clone()
            }
        }
    }

    /// The box has the keyboard and holds something not saved yet.
    pub fn is_typing(&self, window: &Window, cx: &App) -> bool {
        !self.is_empty(cx) && self.input.read(cx).focus_handle(cx).is_focused(window)
    }

    pub fn clear(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    /// Asks Keychain whether a key is stored. It does not read the key, so it shows no
    /// prompt; it still runs off the UI thread, as every Keychain call here does.
    pub fn check(&mut self, cx: &mut Context<Self>) {
        self.run(false, cx, |keychain| {
            Ok(match keychain.has_key()? {
                true => KeyState::Stored("A key is stored in macOS Keychain.".to_string()),
                false => KeyState::NotStored("No key is stored. Paste one and press Save."),
            })
        });
    }

    /// Saves what is in the box. [`KeySaved`] follows only if Keychain took it.
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = match ApiKey::new(self.input.read(cx).value().to_string()) {
            Ok(key) => key,
            Err(err) => {
                self.state = KeyState::Problem(paste_problem(&err).to_string());
                cx.notify();
                return;
            }
        };
        // Cleared at once, so the key is never on screen after Save.
        self.clear(window, cx);
        self.run(true, cx, move |keychain| {
            keychain.store(&key)?;
            let text = saved_text(&key);
            Ok(match key.warning() {
                Some(_) => KeyState::StoredShort(text),
                None => KeyState::Stored(text),
            })
        });
    }

    pub fn remove(&mut self, cx: &mut Context<Self>) {
        self.run(false, cx, |keychain| {
            keychain.remove()?;
            Ok(KeyState::NotStored("Removed. No key is stored."))
        });
    }

    /// Runs one Keychain call in the background, then keeps what it found.
    fn run(
        &mut self,
        is_save: bool,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Keychain) -> Result<KeyState, KeyError> + Send + 'static,
    ) {
        if self.is_busy() {
            return;
        }
        self.state = KeyState::Asking;
        let keychain = self.keychain.clone();
        let task = cx.background_spawn(async move { work(&keychain) });
        self._task = cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if is_save && result.is_ok() {
                    cx.emit(KeySaved);
                }
                this.state =
                    result.unwrap_or_else(|err| KeyState::Problem(keychain_problem(&err, is_save)));
                cx.notify();
            });
        });
        cx.notify();
    }

    #[cfg(test)]
    pub fn keychain(&self) -> &Keychain {
        &self.keychain
    }
}

/// The one the runs read the key from.
#[cfg(not(test))]
fn keychain() -> Keychain {
    let service = std::env::var(crate::backend::KEYCHAIN_SERVICE_ENV).ok();
    crate::backend::key_source(service.as_deref())
}

#[cfg(test)]
fn keychain() -> Keychain {
    Keychain::default()
}

/// A short key may have been cut off when copied, so that is said too; the key itself never is.
fn saved_text(key: &ApiKey) -> String {
    match key.warning() {
        Some(_) => format!(
            "Saved. The key is only {} characters, so check it was copied whole.",
            key.secret().chars().count()
        ),
        None => "Saved in macOS Keychain.".to_string(),
    }
}

/// Why the pasted text is not a key. Never echoes the text.
fn paste_problem(err: &KeyError) -> &'static str {
    match err {
        KeyError::Empty => "Paste a key first.",
        _ => "That isn't a key: it has spaces or characters a key can't contain.",
    }
}

/// The box is empty after a save, so trying again starts with pasting.
fn keychain_problem(err: &KeyError, is_save: bool) -> String {
    match (err, is_save) {
        (KeyError::AccessDenied, true) => {
            "macOS didn't allow access to the key. Paste it again and choose Always Allow."
                .to_string()
        }
        (KeyError::AccessDenied, false) => err.to_string(),
        (_, true) => format!("Paste the key again. Keychain didn't save it: {err}"),
        (_, false) => format!("Keychain didn't do it: {err}"),
    }
}

#[cfg(test)]
mod fake_keychain {
    use std::sync::{Arc, Mutex};

    use doc_packer_core::provider::{ApiKey, KeyError};

    /// Does what core's `KeychainKeySource` does, in memory.
    #[derive(Clone, Default)]
    pub struct FakeKeychain {
        key: Arc<Mutex<Option<ApiKey>>>,
        /// As if the user pressed Deny.
        denies: Arc<Mutex<bool>>,
    }

    impl FakeKeychain {
        pub fn has_key(&self) -> Result<bool, KeyError> {
            Ok(self.key.lock().unwrap().is_some())
        }

        pub fn store(&self, key: &ApiKey) -> Result<(), KeyError> {
            if *self.denies.lock().unwrap() {
                return Err(KeyError::AccessDenied);
            }
            *self.key.lock().unwrap() = Some(key.clone());
            Ok(())
        }

        pub fn remove(&self) -> Result<(), KeyError> {
            *self.key.lock().unwrap() = None;
            Ok(())
        }

        pub fn deny(&self, denies: bool) {
            *self.denies.lock().unwrap() = denies;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAKE: &str = "fake-key-not-real";

    #[test]
    fn a_save_says_saved_and_never_shows_the_key() {
        let long = ApiKey::new(format!("{FAKE}{}", "x".repeat(200))).unwrap();
        assert_eq!(saved_text(&long), "Saved in macOS Keychain.");

        let text = saved_text(&ApiKey::new(FAKE).unwrap());
        assert!(text.contains("only 17 characters"), "{text}");
        assert!(!text.contains(FAKE), "{text}");
    }

    #[test]
    fn a_bad_paste_is_explained_without_echoing_it() {
        let err = ApiKey::new("fake key with spaces").unwrap_err();
        let text = paste_problem(&err);
        assert!(!text.contains("fake"), "{text}");
        assert_eq!(
            paste_problem(&ApiKey::new("  ").unwrap_err()),
            "Paste a key first."
        );
    }

    #[test]
    fn a_cancelled_prompt_is_said_plainly() {
        assert_eq!(
            keychain_problem(&KeyError::AccessDenied, false),
            "macOS didn't allow access to the key. Try again and choose Always Allow"
        );
        // Or the next click would only say "Paste a key first."
        assert_eq!(
            keychain_problem(&KeyError::AccessDenied, true),
            "macOS didn't allow access to the key. Paste it again and choose Always Allow."
        );
    }
}
