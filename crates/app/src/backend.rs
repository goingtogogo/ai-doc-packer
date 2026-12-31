//! Where model replies come from (live, replay or a mock script), the as-of date of a
//! run, and the packs the chat can build. Read from the environment once, at the UI edge.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use chrono::NaiveDate;
use doc_packer_core::packs::{Pack, Packs};
use doc_packer_core::provider::key::NEBIUS_KEYCHAIN_SERVICE;
use doc_packer_core::provider::{
    ApiKey, KeyError, KeySource, KeychainKeySource, MockProvider, Provider, ProviderConfig,
    ReplayDefaults, ReplayProvider,
};

/// Set to a cassette folder (for example `evals/cassettes/v1`) to replay recorded model
/// replies instead of calling the live provider: no key, no network, no cost.
pub const REPLAY_ENV: &str = "AIDM_REPLAY_DIR";
/// Set to a mock script (the JSON `docpack --provider mock --mock-script` reads) to answer
/// every model call from it, in order. For demos and screenshots: nothing is sent.
pub const MOCK_SCRIPT_ENV: &str = "AIDM_MOCK_SCRIPT";
/// Replay or mock mode only: the as-of date, `YYYY-MM-DD`. Ignored in live mode, where
/// the rules always judge against today (spec §7.5).
pub const AS_OF_ENV: &str = "AIDM_AS_OF";
/// Overrides the Keychain service, as in the CLI. Tests point it at an empty service, so
/// a stray live call fails at the key read instead of spending money.
pub const KEYCHAIN_SERVICE_ENV: &str = "AIDM_KEYCHAIN_SERVICE";
/// Overrides the folder pack YAML files are read from.
pub const PACKS_DIR_ENV: &str = "AIDM_PACKS_DIR";

/// Where model replies come from.
#[derive(Clone)]
pub enum Backend {
    /// The provider from `provider.toml`, key from Keychain. Costs money.
    Live,
    /// Recorded replies from this folder. A request with no recording fails.
    Replay(PathBuf),
    /// Scripted replies, shared by every run of the app session.
    Mock(MockProvider),
}

impl Backend {
    /// A mock script wins over a replay folder; neither set (or blank) means live.
    pub fn from_env(
        replay_dir: Option<&str>,
        mock_script: Option<&str>,
    ) -> anyhow::Result<Backend> {
        if let Some(script) = non_blank(mock_script) {
            let mock = MockProvider::from_file(Path::new(script))
                .with_context(|| format!("{MOCK_SCRIPT_ENV} {script}"))?
                .without_log();
            return Ok(Backend::Mock(mock));
        }
        Ok(match non_blank(replay_dir) {
            Some(dir) => Backend::Replay(PathBuf::from(dir)),
            None => Backend::Live,
        })
    }

    /// Nothing is sent and nothing is spent.
    pub fn is_offline(&self) -> bool {
        !matches!(self, Backend::Live)
    }

    /// The footer's hover text when offline, so a mock or replay session never looks like
    /// a live one; `None` when live.
    pub fn offline_note(&self) -> Option<&'static str> {
        match self {
            Backend::Live => None,
            Backend::Replay(_) => Some("Replay mode: recorded answers; nothing is sent or spent."),
            Backend::Mock(_) => Some("Mock mode: scripted answers; nothing is sent or spent."),
        }
    }

    /// Builds the provider. Live reads Keychain here, which may show a dialog, so call it on
    /// the background thread.
    pub fn provider(
        &self,
        config: &ProviderConfig,
        keychain_service: Option<&str>,
    ) -> anyhow::Result<Provider> {
        match self {
            Backend::Replay(dir) => Ok(Provider::replay(&ReplayProvider::new(dir.clone()))),
            Backend::Mock(mock) => Ok(Provider::mock(mock)),
            // The real key is not read here, so it can't reach a program on this Mac.
            Backend::Live if config.runs_on_this_mac() => Ok(Provider::live(
                &config.base_url,
                &ApiKey::new("no-key-needed")?,
            )),
            Backend::Live => {
                let key = key_source(keychain_service)
                    .api_key()
                    .context("reading the API key")?;
                Ok(Provider::live(&config.base_url, &key))
            }
        }
    }
}

/// Where the key is read and saved: `KEYCHAIN_SERVICE_ENV`'s service if set, else
/// `aidm-nebius`. Settings uses the same one, so a saved key is the key the runs read.
pub fn key_source(keychain_service: Option<&str>) -> KeychainKeySource {
    let service = key_service(keychain_service);
    // Every Keychain call in the app starts here, so no test can reach the user's own key.
    #[cfg(test)]
    assert_ne!(
        service, NEBIUS_KEYCHAIN_SERVICE,
        "a test tried to use the real key"
    );
    KeychainKeySource::new(service)
}

fn key_service(keychain_service: Option<&str>) -> &str {
    non_blank(keychain_service).unwrap_or(NEBIUS_KEYCHAIN_SERVICE)
}

/// The footer's short line when a run failed for want of a usable key, or `None` for any
/// other error. The Keychain's own text is kept for the hover.
pub fn key_problem_text(err: &anyhow::Error) -> Option<&'static str> {
    let key_err = err
        .chain()
        .find_map(|cause| cause.downcast_ref::<KeyError>())?;
    Some(match key_err {
        KeyError::AccessDenied => {
            "macOS didn't allow access to the key; try again and choose Always Allow"
        }
        KeyError::Keychain { .. } => "Couldn't read the API key; check it in Settings",
        _ => "No API key; add it in Settings",
    })
}

fn non_blank(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// Today when live. Offline: `AS_OF_ENV`, else the cassette folder's date (spec §10),
/// else today. `today` is passed in so only the UI edge reads the clock.
pub fn run_as_of(backend: &Backend, as_of_env: Option<&str>, today: NaiveDate) -> NaiveDate {
    if !backend.is_offline() {
        return today;
    }
    let from_env =
        as_of_env.and_then(|text| NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d").ok());
    let from_cassettes = || match backend {
        Backend::Replay(dir) => ReplayDefaults::load(dir).ok().flatten().map(|d| d.as_of),
        _ => None,
    };
    from_env.or_else(from_cassettes).unwrap_or(today)
}

/// The folder pack files are read from: `PACKS_DIR_ENV`, else the repo's `packs/`.
/// Packs are read at run time, so an edited pack takes effect without a rebuild (spec §5).
pub fn packs_dir(env_value: Option<&str>) -> PathBuf {
    match non_blank(env_value) {
        Some(dir) => PathBuf::from(dir),
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs"),
    }
}

/// Every pack in the folder, sorted by id.
pub fn list_packs(packs: &Packs) -> anyhow::Result<Vec<Pack>> {
    let mut list = Vec::new();
    for id in packs.ids()? {
        list.push(
            packs
                .named(&id)
                .with_context(|| format!("pack {id} is not valid"))?,
        );
    }
    list.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;
    use doc_packer_core::provider::{ChatRequest, Message};
    use std::fs;
    use std::ops::ControlFlow;
    use tempfile::TempDir;

    fn shipped() -> Vec<Pack> {
        list_packs(&Packs::open(&packs_dir(None)).unwrap()).unwrap()
    }

    #[test]
    fn the_environment_picks_mock_then_replay_then_live() {
        assert!(matches!(
            Backend::from_env(Some("evals/cassettes/v1"), None).unwrap(),
            Backend::Replay(dir) if dir == Path::new("evals/cassettes/v1")
        ));
        assert!(matches!(
            Backend::from_env(Some("  "), None).unwrap(),
            Backend::Live
        ));
        assert!(matches!(
            Backend::from_env(None, None).unwrap(),
            Backend::Live
        ));

        let dir = TempDir::new().unwrap();
        let script = dir.path().join("script.json");
        fs::write(&script, r#"[{"kind": "timeout"}]"#).unwrap();
        let mock = Backend::from_env(Some("x"), script.to_str()).unwrap();
        assert!(matches!(mock, Backend::Mock(_)));
        assert!(mock.is_offline());
        assert!(
            mock.offline_note()
                .is_some_and(|note| note.starts_with("Mock"))
        );
        assert_eq!(Backend::Live.offline_note(), None);

        assert!(Backend::from_env(None, Some("/no/such/script.json")).is_err());
    }

    #[test]
    fn the_mock_from_the_environment_keeps_no_request_log() {
        let dir = TempDir::new().unwrap();
        let script = dir.path().join("script.json");
        let reply = r#"[{"kind": "reply", "content": "ok", "finish_reason": "stop"}]"#;
        fs::write(&script, reply).unwrap();
        let backend = Backend::from_env(None, script.to_str()).unwrap();
        let provider = backend.provider(&ProviderConfig::default(), None).unwrap();
        let request = ChatRequest::new("model", vec![Message::user("hi")]);
        let answer = provider.chat(&request, &mut |_| ControlFlow::Continue(()));
        assert_eq!(answer.unwrap().content, "ok");
        // One mock serves the whole app session: a log would keep every request.
        let Backend::Mock(mock) = backend else {
            panic!("expected the mock backend")
        };
        assert!(mock.requests().is_empty());
        assert!(mock.bodies().is_empty());
    }

    /// A Keychain service that holds no key, as in the CLI's tests.
    const NO_KEY_SERVICE: &str = "aidm-test-no-such-key";

    #[test]
    fn live_with_an_empty_keychain_service_is_an_error() {
        // `KEYCHAIN_SERVICE_ENV` exists for this: a test that reaches the live branch
        // fails at the key read instead of spending money with the owner's real key.
        let result = Backend::Live.provider(&ProviderConfig::default(), Some(NO_KEY_SERVICE));
        let err = result.expect_err("no key, so no provider");
        assert_eq!(
            key_problem_text(&err),
            Some("No API key; add it in Settings"),
            "{err:#}"
        );
    }

    #[test]
    fn a_model_on_this_mac_needs_no_key() {
        let config = ProviderConfig {
            base_url: "http://127.0.0.1:8089/v1".to_string(),
            ..ProviderConfig::default()
        };
        assert!(
            Backend::Live
                .provider(&config, Some(NO_KEY_SERVICE))
                .is_ok()
        );
    }

    #[test]
    fn the_footer_line_for_a_key_problem_is_short_and_plain() {
        let wrap = |err: KeyError| anyhow::Error::new(err).context("reading the API key");
        let denied = wrap(KeyError::AccessDenied);
        assert_eq!(
            key_problem_text(&denied),
            Some("macOS didn't allow access to the key; try again and choose Always Allow")
        );
        let raw = wrap(KeyError::Keychain {
            code: -25293,
            message: "The user name or passphrase you entered is not correct.".into(),
        });
        let short = key_problem_text(&raw).unwrap();
        assert!(
            !short.contains("-25293") && !short.contains("passphrase"),
            "{short}"
        );
        assert_eq!(
            key_problem_text(&wrap(KeyError::Empty)),
            Some("No API key; add it in Settings")
        );
        assert_eq!(key_problem_text(&anyhow::anyhow!("disk full")), None);
    }

    #[test]
    fn the_key_source_follows_the_override() {
        assert_eq!(key_service(None), "aidm-nebius");
        assert_eq!(key_service(Some(" ")), "aidm-nebius");
        assert_eq!(key_source(Some("aidm-test")).service(), "aidm-test");
    }

    /// `key_source` only names the item, so this makes no Keychain call even without the guard.
    #[test]
    fn a_test_that_would_use_the_real_key_panics() {
        for service in [None, Some(" "), Some("aidm-nebius")] {
            let panic = std::panic::catch_unwind(|| key_source(service)).unwrap_err();
            let message = panic.downcast_ref::<String>().unwrap();
            assert!(
                message.contains("a test tried to use the real key"),
                "{message}"
            );
        }
    }

    #[test]
    fn as_of_override_only_applies_offline() {
        let today: NaiveDate = "2026-12-10".parse().unwrap();
        let replay = Backend::Replay(PathBuf::from("x"));
        assert_eq!(
            run_as_of(&replay, Some("2026-12-01"), today).to_string(),
            "2026-12-01"
        );
        assert_eq!(run_as_of(&replay, Some("bad"), today), today);
        assert_eq!(run_as_of(&Backend::Live, Some("2026-12-01"), today), today);
    }

    #[test]
    fn replay_with_no_date_uses_the_cassette_folders_date_on_any_day() {
        let cassettes = TempDir::new().unwrap();
        fs::write(
            cassettes.path().join("defaults.toml"),
            "as_of = \"2026-05-01\"\n[owner]\nname = \"Jordan Fixture\"\n",
        )
        .unwrap();
        let replay = Backend::Replay(cassettes.path().to_path_buf());
        for today in ["2026-12-10", "2031-01-01"] {
            let today: NaiveDate = today.parse().unwrap();
            assert_eq!(run_as_of(&replay, None, today).to_string(), "2026-05-01");
        }
        // The environment's date still wins.
        let today: NaiveDate = "2026-12-10".parse().unwrap();
        assert_eq!(
            run_as_of(&replay, Some("2026-12-01"), today).to_string(),
            "2026-12-01"
        );
    }

    #[test]
    fn the_shipped_packs_are_listed() {
        let ids: Vec<String> = shipped().into_iter().map(|p| p.id).collect();
        assert_eq!(ids, vec!["rental", "uk-visa"]);
    }
}
