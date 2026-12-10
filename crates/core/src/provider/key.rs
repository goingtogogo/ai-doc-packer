//! The provider API key. It lives in the macOS Keychain only (spec §11): there is no
//! environment-variable or file fallback, so a key can't leak into a shell history, a
//! config file or a log.
//!
//! `KeySource` is a small trait so code that needs a key can be tested with a fake one,
//! and so tests never read the real Keychain item.

use std::fmt;

/// The Keychain service name the key is stored under (the same one the provider spike used).
pub const NEBIUS_KEYCHAIN_SERVICE: &str = "aidm-nebius";

/// Keys this long or shorter get a warning: the interactive `security add-generic-password
/// -w` prompt silently cuts input at about 128 characters, and Nebius keys are longer. A cut
/// key fails every call with HTTP 401, which looks like a provider problem.
pub const SHORT_KEY_WARNING_LEN: usize = 128;

/// The command that stores the key whole: from the clipboard, not the interactive prompt.
const STORE_HINT: &str = "copy the key, then run: security add-generic-password -U -s aidm-nebius -a \"$USER\" -w \"$(pbpaste)\"";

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
        // The key goes into the `Authorization` header, and the HTTP crate panics on a
        // header value with a control character, a space inside it or non-ASCII text. API
        // keys are plain visible ASCII, so anything else means a bad paste.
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
    /// The key holds a control character, a space or non-ASCII text, so it can't be sent
    /// in an HTTP header. The message never says which character, so it can't leak part
    /// of the key.
    #[error(
        "the API key has characters an API key can't contain (control characters, spaces or non-ASCII); {STORE_HINT}"
    )]
    BadCharacters,
    /// Any other Keychain failure, for example the user denied access. `message` is the
    /// system's text for the error code.
    #[error("Keychain error {code}: {message}")]
    Keychain { code: i32, message: String },
    /// Keychain exists only on macOS; other platforms have no key store yet.
    #[error("reading the API key needs the macOS Keychain, which this platform does not have")]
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

/// Turns the raw bytes of a Keychain item into a key. Kept apart from the Keychain call so
/// tests can cover it on every platform without a real item.
fn key_from_bytes(bytes: Vec<u8>) -> Result<ApiKey, KeyError> {
    let text = String::from_utf8(bytes).map_err(|_| KeyError::NotText)?;
    ApiKey::new(text)
}

/// Finds the first generic password stored under `service`, whatever its account, like
/// `security find-generic-password -s <service> -w`. The spike stored the key with
/// account `$USER`; searching by service alone means we don't have to guess the account.
#[cfg(target_os = "macos")]
fn read_keychain(service: &str) -> Result<Vec<u8>, KeyError> {
    use security_framework::item::{ItemClass, ItemSearchOptions, SearchResult};

    // The "item not found" status from Security.framework's SecBase.h.
    const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

    let results = ItemSearchOptions::new()
        .class(ItemClass::generic_password())
        .service(service)
        .load_data(true)
        .limit(1)
        .search()
        .map_err(|err| {
            if err.code() == ERR_SEC_ITEM_NOT_FOUND {
                KeyError::NotFound {
                    service: service.to_string(),
                }
            } else {
                KeyError::Keychain {
                    code: err.code(),
                    message: err.message().unwrap_or_else(|| "unknown error".to_string()),
                }
            }
        })?;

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

/// Not macOS: there is no Keychain, and on purpose no fallback.
#[cfg(not(target_os = "macos"))]
fn read_keychain(_service: &str) -> Result<Vec<u8>, KeyError> {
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

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn other_platforms_have_no_key_source() {
        let err = KeychainKeySource::nebius().api_key().unwrap_err();
        assert_eq!(err, KeyError::Unsupported);
    }
}
