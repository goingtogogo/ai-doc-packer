//! The API key, from the macOS Keychain only (spec §11): no env or file fallback, so it
//! can't leak into shell history, config or logs.

use std::fmt;

/// The Keychain service name the key is stored under (the same one the provider spike used).
pub const NEBIUS_KEYCHAIN_SERVICE: &str = "aidm-nebius";

/// Shorter keys get a warning: `security -w` cuts input at ~128 characters, and a cut key
/// fails with a 401 that looks like a provider problem.
pub const SHORT_KEY_WARNING_LEN: usize = 128;

/// How to store the key whole: in the app, or from the clipboard, not the interactive prompt.
const STORE_HINT: &str = "add it in the app's Settings, or copy the key, then run: security add-generic-password -U -s aidm-nebius -a \"$USER\" -w \"$(pbpaste)\"";

/// An API key. `Debug` and `Display` never show it; use `secret()` only to build the
/// request header.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    /// Wraps a key, trimming the newline a copy-paste may add. An empty key is an error,
    /// and so is a key with characters an HTTP header can't carry.
    pub fn new(key: impl Into<String>) -> Result<ApiKey, KeyError> {
        let key = key.into().trim().to_string();
        if key.is_empty() {
            return Err(KeyError::Empty);
        }
        // The HTTP crate panics on a header with control characters, spaces or non-ASCII; real
        // keys are plain ASCII, so anything else is a bad paste.
        if !key.chars().all(|c| c.is_ascii_graphic()) {
            return Err(KeyError::BadCharacters);
        }
        Ok(ApiKey(key))
    }

    pub fn secret(&self) -> &str {
        &self.0
    }

    /// A warning to show if the key looks cut off, or `None`. Core does not print it: the
    /// app shows it in Settings and the CLI on stderr.
    pub fn warning(&self) -> Option<String> {
        let len = self.0.chars().count();
        if len > SHORT_KEY_WARNING_LEN {
            return None;
        }
        Some(format!(
            "the API key is only {len} characters, so it may have been cut off when stored; {STORE_HINT}"
        ))
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ApiKey(<{} chars hidden>)", self.0.chars().count())
    }
}

/// Why no key could be read. No variant ever holds the key itself.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    #[error("no API key in Keychain under service '{service}'; {STORE_HINT}")]
    NotFound { service: String },
    #[error("the API key in Keychain is empty; {STORE_HINT}")]
    Empty,
    #[error("the API key in Keychain is not valid UTF-8 text; {STORE_HINT}")]
    NotText,
    /// The key can't go in an HTTP header. The message never says which character, so no
    /// part of the key leaks.
    #[error(
        "the API key has characters an API key can't contain (control characters, spaces or non-ASCII); {STORE_HINT}"
    )]
    BadCharacters,
    /// The user pressed Cancel or Deny on macOS's "allow access to the key" prompt.
    #[error("macOS didn't allow access to the key. Try again and choose Always Allow")]
    AccessDenied,
    /// Any other Keychain failure, for example the user denied access. `message` is the
    /// system's text for the error code.
    #[error("Keychain error {code}: {message}")]
    Keychain { code: i32, message: String },
    /// Keychain exists only on macOS; other platforms have no key store yet.
    #[error("the API key needs the macOS Keychain, which this platform does not have")]
    Unsupported,
}

/// Somewhere an API key can be read from.
pub trait KeySource {
    fn api_key(&self) -> Result<ApiKey, KeyError>;
}

/// Reads the key from a generic-password item in the user's Keychain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeychainKeySource {
    service: String,
}

impl KeychainKeySource {
    pub fn new(service: impl Into<String>) -> KeychainKeySource {
        KeychainKeySource {
            service: service.into(),
        }
    }

    /// The source the app uses: service `aidm-nebius`.
    pub fn nebius() -> KeychainKeySource {
        KeychainKeySource::new(NEBIUS_KEYCHAIN_SERVICE)
    }

    pub fn service(&self) -> &str {
        &self.service
    }
}

impl KeySource for KeychainKeySource {
    fn api_key(&self) -> Result<ApiKey, KeyError> {
        key_from_bytes(read_keychain(&self.service)?)
    }
}

impl KeychainKeySource {
    /// Whether an item exists, without reading the key: only reading it shows macOS's
    /// access prompt, so Settings can ask this on open.
    pub fn has_key(&self) -> Result<bool, KeyError> {
        keychain_has_item(&self.service)
    }

    /// Replaces any key under this service with `key`. The new key is written first, so a
    /// failed save keeps the old one; then items under other accounts (such as one stored
    /// with `security -a "$USER"`) go, so a read never finds a stale key.
    pub fn store(&self, key: &ApiKey) -> Result<(), KeyError> {
        add_keychain_item(&self.service, key)?;
        remove_other_accounts(&self.service)
    }

    /// Removes every key under this service. Nothing to remove is not an error.
    pub fn remove(&self) -> Result<(), KeyError> {
        remove_keychain_items(&self.service)
    }
}

/// Turns the raw bytes of a Keychain item into a key. Kept apart from the Keychain call so
/// tests can cover it on every platform without a real item.
fn key_from_bytes(bytes: Vec<u8>) -> Result<ApiKey, KeyError> {
    let text = String::from_utf8(bytes).map_err(|_| KeyError::NotText)?;
    ApiKey::new(text)
}

/// The "item not found" status from Security.framework's SecBase.h.
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
/// errSecUserCanceled: the user pressed Cancel on the access prompt.
const ERR_SEC_USER_CANCELED: i32 = -128;
/// The account new items are stored under; reads ignore the account.
#[cfg(target_os = "macos")]
const KEYCHAIN_ACCOUNT: &str = "aidm";

/// A Keychain status code as a `KeyError`. Apart from the Keychain calls so every platform
/// can test it.
fn keychain_error(code: i32, message: Option<String>, service: &str) -> KeyError {
    match code {
        ERR_SEC_ITEM_NOT_FOUND => KeyError::NotFound {
            service: service.to_string(),
        },
        ERR_SEC_USER_CANCELED => KeyError::AccessDenied,
        _ => KeyError::Keychain {
            code,
            message: message.unwrap_or_else(|| "unknown error".to_string()),
        },
    }
}

#[cfg(target_os = "macos")]
fn from_security(err: security_framework::base::Error, service: &str) -> KeyError {
    keychain_error(err.code(), err.message(), service)
}

/// The first generic password under `service`, whatever its account, so we don't have to
/// guess which account stored it.
#[cfg(target_os = "macos")]
fn read_keychain(service: &str) -> Result<Vec<u8>, KeyError> {
    use security_framework::item::{ItemClass, ItemSearchOptions, SearchResult};

    let results = ItemSearchOptions::new()
        .class(ItemClass::generic_password())
        .service(service)
        .load_data(true)
        .limit(1)
        .search()
        .map_err(|err| from_security(err, service))?;

    // With `load_data` the item comes back as its bytes; anything else means no usable item.
    results
        .into_iter()
        .find_map(|result| match result {
            SearchResult::Data(bytes) => Some(bytes),
            _ => None,
        })
        .ok_or_else(|| KeyError::NotFound {
            service: service.to_string(),
        })
}

#[cfg(target_os = "macos")]
fn keychain_has_item(service: &str) -> Result<bool, KeyError> {
    use security_framework::item::{ItemClass, ItemSearchOptions};

    // Attributes, not data: reading the data is what shows the access prompt.
    let found = ItemSearchOptions::new()
        .class(ItemClass::generic_password())
        .service(service)
        .load_attributes(true)
        .limit(1)
        .search();
    match found {
        // Not found comes back as an error, so any success means an item exists.
        Ok(_) => Ok(true),
        Err(err) if err.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(false),
        Err(err) => Err(from_security(err, service)),
    }
}

#[cfg(target_os = "macos")]
fn add_keychain_item(service: &str, key: &ApiKey) -> Result<(), KeyError> {
    security_framework::passwords::set_generic_password(
        service,
        KEYCHAIN_ACCOUNT,
        key.secret().as_bytes(),
    )
    .map_err(|err| from_security(err, service))
}

/// Deletes the items under `service` whose account is not ours.
#[cfg(target_os = "macos")]
fn remove_other_accounts(service: &str) -> Result<(), KeyError> {
    use security_framework::item::{ItemClass, ItemSearchOptions, Limit};
    use security_framework::passwords::delete_generic_password;

    let found = ItemSearchOptions::new()
        .class(ItemClass::generic_password())
        .service(service)
        .load_attributes(true)
        .limit(Limit::All)
        .search();
    let items = match found {
        Ok(items) => items,
        Err(err) if err.code() == ERR_SEC_ITEM_NOT_FOUND => return Ok(()),
        Err(err) => return Err(from_security(err, service)),
    };
    let accounts = items
        .iter()
        .filter_map(|item| item.simplify_dict())
        .filter_map(|attributes| attributes.get("acct").cloned());
    for account in accounts {
        if account == KEYCHAIN_ACCOUNT {
            continue;
        }
        match delete_generic_password(service, &account) {
            Ok(()) => {}
            Err(err) if err.code() == ERR_SEC_ITEM_NOT_FOUND => {}
            Err(err) => return Err(from_security(err, service)),
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn remove_keychain_items(service: &str) -> Result<(), KeyError> {
    use security_framework::item::{ItemClass, ItemSearchOptions};

    // Older Keychains delete one match per call, so repeat until none is left; the cap
    // stops a Keychain that keeps reporting success from looping forever.
    for _ in 0..20 {
        let deleted = ItemSearchOptions::new()
            .class(ItemClass::generic_password())
            .service(service)
            .delete();
        match deleted {
            Ok(()) => continue,
            Err(err) if err.code() == ERR_SEC_ITEM_NOT_FOUND => return Ok(()),
            Err(err) => return Err(from_security(err, service)),
        }
    }
    Ok(())
}

/// Not macOS: there is no Keychain, and on purpose no fallback.
#[cfg(not(target_os = "macos"))]
fn read_keychain(_service: &str) -> Result<Vec<u8>, KeyError> {
    Err(KeyError::Unsupported)
}

#[cfg(not(target_os = "macos"))]
fn keychain_has_item(_service: &str) -> Result<bool, KeyError> {
    Err(KeyError::Unsupported)
}

#[cfg(not(target_os = "macos"))]
fn add_keychain_item(_service: &str, _key: &ApiKey) -> Result<(), KeyError> {
    Err(KeyError::Unsupported)
}

#[cfg(not(target_os = "macos"))]
fn remove_other_accounts(_service: &str) -> Result<(), KeyError> {
    Err(KeyError::Unsupported)
}

#[cfg(not(target_os = "macos"))]
fn remove_keychain_items(_service: &str) -> Result<(), KeyError> {
    Err(KeyError::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in for Keychain, so no test reads the real key.
    struct FakeKeySource(Result<String, KeyError>);

    impl KeySource for FakeKeySource {
        fn api_key(&self) -> Result<ApiKey, KeyError> {
            ApiKey::new(self.0.clone()?)
        }
    }

    fn key_of_len(len: usize) -> ApiKey {
        ApiKey::new("k".repeat(len)).unwrap()
    }

    #[test]
    fn key_of_128_chars_or_fewer_warns() {
        for len in [1, 64, 128] {
            let warning = key_of_len(len).warning().expect("should warn");
            assert!(
                warning.contains(&format!("only {len} characters")),
                "{warning}"
            );
            assert!(warning.contains("pbpaste"), "{warning}");
        }
    }

    #[test]
    fn key_longer_than_128_chars_does_not_warn() {
        assert_eq!(key_of_len(129).warning(), None);
        assert_eq!(key_of_len(300).warning(), None);
    }

    #[test]
    fn warning_never_contains_the_key() {
        let key = ApiKey::new("secret-abc-123").unwrap();
        assert!(!key.warning().unwrap().contains("secret-abc-123"));
    }

    #[test]
    fn debug_hides_the_key() {
        let key = ApiKey::new("secret-abc-123").unwrap();
        let shown = format!("{key:?}");
        assert!(!shown.contains("secret"), "{shown}");
        assert_eq!(shown, "ApiKey(<14 chars hidden>)");
    }

    #[test]
    fn surrounding_whitespace_is_trimmed() {
        let key = ApiKey::new("  abc\n").unwrap();
        assert_eq!(key.secret(), "abc");
    }

    #[test]
    fn empty_key_is_an_error() {
        assert_eq!(ApiKey::new(" \n"), Err(KeyError::Empty));
    }

    #[test]
    fn key_with_characters_a_header_cannot_carry_is_an_error() {
        for bad in [
            "sk-ab\ncd",
            "sk-ab\u{7}cd",
            "sk-ab cd",
            "sk-abé",
            "sk-ab\u{7f}",
        ] {
            let err = ApiKey::new(bad).unwrap_err();
            assert_eq!(err, KeyError::BadCharacters, "{bad:?}");
            // The message must not echo any part of the key.
            assert!(!err.to_string().contains("sk-ab"), "{err}");
        }
    }

    #[test]
    fn fake_source_works_through_the_trait() {
        let source: Box<dyn KeySource> = Box::new(FakeKeySource(Ok("k".repeat(200))));
        let key = source.api_key().unwrap();
        assert_eq!(key.secret().len(), 200);
        assert_eq!(key.warning(), None);

        let missing = FakeKeySource(Err(KeyError::NotFound {
            service: "aidm-nebius".into(),
        }));
        let err = missing.api_key().unwrap_err();
        assert!(err.to_string().contains("pbpaste"), "{err}");
    }

    #[test]
    fn keychain_bytes_become_a_key() {
        let key = key_from_bytes(b"k".repeat(200)).unwrap();
        assert_eq!(key.secret().len(), 200);
        assert_eq!(key.warning(), None);
    }

    #[test]
    fn short_keychain_bytes_give_a_key_with_a_warning() {
        // A key cut at 128 characters by the interactive `security -w` prompt.
        let key = key_from_bytes(b"k".repeat(128)).unwrap();
        assert!(key.warning().unwrap().contains("only 128 characters"));
    }

    #[test]
    fn invalid_utf8_keychain_bytes_are_not_text() {
        assert_eq!(
            key_from_bytes(vec![0xff, 0xfe, 0x41]),
            Err(KeyError::NotText)
        );
    }

    #[test]
    fn empty_keychain_bytes_are_empty() {
        assert_eq!(key_from_bytes(b"\n".to_vec()), Err(KeyError::Empty));
    }

    #[test]
    fn nebius_source_uses_the_spike_service_name() {
        assert_eq!(KeychainKeySource::nebius().service(), "aidm-nebius");
    }

    /// Looks up a service nobody has, so the real `aidm-nebius` item is never touched.
    #[cfg(target_os = "macos")]
    #[test]
    fn missing_keychain_item_is_not_found() {
        let service = "aidm-test-no-such-service-34";
        let err = KeychainKeySource::new(service).api_key().unwrap_err();
        assert_eq!(
            err,
            KeyError::NotFound {
                service: service.to_string()
            }
        );
    }

    #[test]
    fn a_cancelled_prompt_says_so_in_plain_words() {
        let err = keychain_error(-128, Some("User canceled the operation.".into()), "s");
        assert_eq!(err, KeyError::AccessDenied);
        assert_eq!(
            err.to_string(),
            "macOS didn't allow access to the key. Try again and choose Always Allow"
        );
    }

    #[test]
    fn keychain_codes_map_to_errors() {
        assert_eq!(
            keychain_error(-25300, None, "aidm-x"),
            KeyError::NotFound {
                service: "aidm-x".into()
            }
        );
        assert_eq!(
            keychain_error(-25293, None, "aidm-x"),
            KeyError::Keychain {
                code: -25293,
                message: "unknown error".into()
            }
        );
    }

    /// Removes the test item even when an assert fails, so no run leaves one behind.
    #[cfg(target_os = "macos")]
    struct RemoveOnDrop(KeychainKeySource);

    #[cfg(target_os = "macos")]
    impl Drop for RemoveOnDrop {
        fn drop(&mut self) {
            let _ = self.0.remove();
        }
    }

    /// Writes made-up keys to a test service, never `aidm-nebius`; the process id keeps
    /// two worktrees testing at once apart. Needs a login Keychain, which CI runners lack.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "writes to the login Keychain; run on a Mac with: cargo test -p doc-packer-core -- --ignored round_trip"]
    fn store_has_read_and_remove_round_trip() {
        let service = format!("aidm-test-settings-key-{}", std::process::id());
        let source = KeychainKeySource::new(service.as_str());
        let guard = RemoveOnDrop(source.clone());
        let source = &guard.0;
        source.remove().unwrap();
        assert!(!source.has_key().unwrap());

        // A key stored the old way, with `security -a "$USER"`, is replaced too.
        security_framework::passwords::set_generic_password(&service, "someone", b"fake-old")
            .unwrap();
        assert!(source.has_key().unwrap());
        source.store(&ApiKey::new("fake-key-1").unwrap()).unwrap();
        assert_eq!(source.api_key().unwrap().secret(), "fake-key-1");
        let old = security_framework::passwords::delete_generic_password(&service, "someone");
        assert_eq!(old.unwrap_err().code(), ERR_SEC_ITEM_NOT_FOUND);
        // A second save replaces the first instead of adding another item.
        source.store(&ApiKey::new("fake-key-2").unwrap()).unwrap();
        assert!(source.has_key().unwrap());
        assert_eq!(source.api_key().unwrap().secret(), "fake-key-2");

        source.remove().unwrap();
        assert!(!source.has_key().unwrap());
        assert!(matches!(source.api_key(), Err(KeyError::NotFound { .. })));
        // Removing again is fine.
        source.remove().unwrap();
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn other_platforms_have_no_key_source() {
        let err = KeychainKeySource::nebius().api_key().unwrap_err();
        assert_eq!(err, KeyError::Unsupported);
    }
}
