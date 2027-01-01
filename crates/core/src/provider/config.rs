//! Provider config (`provider.toml`): a missing field means the default. Key-like fields
//! are refused and errors never quote the file, so a misplaced key can't reach a log.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{ChatRequest, Message};

/// The config file's name inside the app data folder.
pub const CONFIG_FILE_NAME: &str = "provider.toml";

/// Nebius Token Factory, the default OpenAI-compatible endpoint.
pub const DEFAULT_BASE_URL: &str = "https://api.tokenfactory.nebius.com/v1";

/// The model for all three roles (docs/model-choice-2026-12.md).
pub const DEFAULT_MODEL: &str = "deepseek-ai/DeepSeek-V4.1-Flash-1017";

/// The fallback chain's secondary model (spec §7 "Fallback chain").
pub const DEFAULT_SECONDARY_MODEL: &str = "nvidia/Nemotron-3.5-Super-VL";

/// The model that runs on this Mac (ADR 0011).
pub const LOCAL_MODEL: &str = "local-qwen3.5-4b";

/// The same model: with a name of its own, the traces show which try answered.
const LOCAL_SECONDARY_MODEL: &str = "local-qwen3.5-4b-secondary";

/// A laptop can need minutes for a long scan.
const LOCAL_TIMEOUT_SECS: u64 = 600;

/// The model on this Mac reads 16,384 tokens at once, its answer included. A page of figures
/// can take a token for every two characters. The first pages say what a document is.
const LOCAL_MAX_TEXT_CHARS: usize = 20_000;

/// Primary-model timeout from the fallback chain (spec §7).
pub const DEFAULT_TIMEOUT_SECS: u64 = 20;

/// For an image the timeout covers the whole reply, not only the silence before it.
const VISION_TIMEOUT_SECS: u64 = 60;

/// Spike budget for the probe's `json_schema` and `image+schema` calls
/// (`MAX_TOKENS_SCHEMA` in `spikes/provider/probe.sh`), which passed in run 2.
const SCHEMA_MAX_TOKENS: u32 = 4000;

/// Field names that look like a secret. Compared lower-case, with `-` read as `_`.
const SECRET_FIELD_NAMES: [&str; 5] = ["api_key", "apikey", "key", "token", "authorization"];

/// Which job a model call does. Each role has its own config, even when they all point at
/// the same model, so one can change without touching the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelRole {
    Classify,
    Plan,
    Vision,
}

impl ModelRole {
    pub const ALL: [ModelRole; 3] = [ModelRole::Classify, ModelRole::Plan, ModelRole::Vision];

    /// The role's name, as used for its TOML table.
    pub fn as_str(self) -> &'static str {
        match self {
            ModelRole::Classify => "classify",
            ModelRole::Plan => "plan",
            ModelRole::Vision => "vision",
        }
    }
}

/// Settings for one model role, or for the secondary model.
#[derive(Debug, Clone, PartialEq)]
pub struct RoleConfig {
    /// Full model id, for example `deepseek-ai/DeepSeek-V4.1-Flash-1017`.
    pub model: String,
    /// Thinking models need room here or they stop with `finish_reason=length`.
    pub max_tokens: u32,
    /// How long to wait for the whole reply before giving up.
    pub timeout_secs: u64,
    /// Extra request fields sent as-is, for example
    /// `chat_template_kwargs = { enable_thinking = false }`.
    pub extra: Map<String, Value>,
    /// The longest document text to send, in characters. `None`: all of it.
    pub max_text_chars: Option<usize>,
}

impl RoleConfig {
    /// Every role gets the schema budget (4000): plan has no spike budget to copy, and
    /// `propose_plan` writes a whole list.
    pub fn default_for(role: ModelRole) -> RoleConfig {
        let mut config = RoleConfig {
            model: DEFAULT_MODEL.to_string(),
            max_tokens: SCHEMA_MAX_TOKENS,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            extra: Map::new(),
            max_text_chars: None,
        };
        if role == ModelRole::Vision {
            // With thinking on, 7 of 12 test images hit the 20 s timeout.
            config
                .extra
                .insert("reasoning_effort".to_string(), json!("none"));
            config.timeout_secs = VISION_TIMEOUT_SECS;
        }
        config
    }

    /// The default secondary: Nemotron with no thinking field, as in its golden run, where
    /// all 54 classify calls gave a usable reply.
    pub fn default_secondary() -> RoleConfig {
        RoleConfig {
            model: DEFAULT_SECONDARY_MODEL.to_string(),
            max_tokens: SCHEMA_MAX_TOKENS,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            extra: Map::new(),
            max_text_chars: None,
        }
    }

    /// The model on this Mac. Thinking is off: with it, a simple question took minutes.
    fn local(model: &str, sampling: Value) -> RoleConfig {
        let mut extra = Map::new();
        if let Value::Object(fields) = sampling {
            extra.extend(fields);
        }
        extra.insert(
            "chat_template_kwargs".to_string(),
            json!({ "enable_thinking": false }),
        );
        RoleConfig {
            model: model.to_string(),
            max_tokens: SCHEMA_MAX_TOKENS,
            timeout_secs: LOCAL_TIMEOUT_SECS,
            extra,
            max_text_chars: Some(LOCAL_MAX_TEXT_CHARS),
        }
    }

    /// A request for this role: its model, budget and extra fields. The caller adds a
    /// schema or tools if the call needs them.
    pub fn request(&self, messages: Vec<Message>) -> ChatRequest {
        let mut request = ChatRequest::new(self.model.clone(), messages);
        request.max_tokens = Some(self.max_tokens);
        request.extra = self.extra.clone();
        request.timeout_secs = Some(self.timeout_secs);
        request
    }
}

/// The whole provider config.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderConfig {
    /// OpenAI-compatible endpoint, ending before `/chat/completions`.
    pub base_url: String,
    pub classify: RoleConfig,
    pub plan: RoleConfig,
    pub vision: RoleConfig,
    /// The fallback model (spec §7).
    pub secondary: RoleConfig,
}

impl Default for ProviderConfig {
    fn default() -> ProviderConfig {
        ProviderConfig {
            base_url: DEFAULT_BASE_URL.to_string(),
            classify: RoleConfig::default_for(ModelRole::Classify),
            plan: RoleConfig::default_for(ModelRole::Plan),
            vision: RoleConfig::default_for(ModelRole::Vision),
            secondary: RoleConfig::default_secondary(),
        }
    }
}

/// Why the config could not be used. No message ever quotes the file's text, because a
/// misplaced key could be in it; they name the field or the line and column instead.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    /// The TOML is malformed, a field has the wrong type, or a field is unknown.
    #[error("invalid provider config at line {line}, column {column}")]
    Parse { line: usize, column: usize },
    /// A field whose name looks like a secret. `field` is the dotted path to it.
    #[error(
        "provider config must not hold secrets: remove '{field}'; the API key belongs in Keychain"
    )]
    SecretField { field: String },
    /// The TOML is well-formed but a value makes no sense.
    #[error("invalid provider config: {field}: {problem}")]
    Invalid { field: String, problem: String },
}

// The file as written: every field optional, so defaults fill the gaps. Kept separate from
// `ProviderConfig` so the rest of the code never deals with `Option`s.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    base_url: Option<String>,
    classify: Option<RoleFile>,
    plan: Option<RoleFile>,
    vision: Option<RoleFile>,
    secondary: Option<RoleFile>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RoleFile {
    model: Option<String>,
    max_tokens: Option<u32>,
    timeout_secs: Option<u64>,
    extra: Option<Map<String, Value>>,
}

impl ProviderConfig {
    /// The config file's path inside the app data folder.
    pub fn path_in(app_dir: &Path) -> PathBuf {
        app_dir.join(CONFIG_FILE_NAME)
    }

    /// Reads the config file. A missing file gives the defaults: a fresh install has none.
    pub fn load(path: &Path) -> Result<ProviderConfig, ConfigError> {
        match std::fs::read_to_string(path) {
            Ok(text) => ProviderConfig::from_toml(&text),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(ProviderConfig::default()),
            Err(source) => Err(ConfigError::Read {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    /// Parses config TOML, fills missing fields with defaults, and checks the values.
    pub fn from_toml(text: &str) -> Result<ProviderConfig, ConfigError> {
        // First pass: a plain table, only to look for secret-looking field names anywhere,
        // including inside `extra`, before anything else can complain about them.
        let table: toml::Table = toml::from_str(text).map_err(|err| parse_error(text, &err))?;
        reject_secret_fields(&table, "")?;

        // Second pass: the typed shape. Parsing the text again (not the table) keeps the
        // error's position in the file.
        let file: ConfigFile = toml::from_str(text).map_err(|err| parse_error(text, &err))?;
        let defaults = ProviderConfig::default();
        let config = ProviderConfig {
            base_url: file.base_url.unwrap_or(defaults.base_url),
            classify: merge_role(file.classify, defaults.classify),
            plan: merge_role(file.plan, defaults.plan),
            vision: merge_role(file.vision, defaults.vision),
            secondary: merge_role(file.secondary, defaults.secondary),
        };
        config.validate()?;
        Ok(config)
    }

    /// For the model on this Mac. The app starts it on a free port, so the address here only
    /// says that nothing leaves the computer.
    pub fn local() -> ProviderConfig {
        let exact = json!({ "temperature": 0 });
        ProviderConfig {
            base_url: "http://127.0.0.1/v1".to_string(),
            classify: RoleConfig::local(LOCAL_MODEL, exact.clone()),
            plan: RoleConfig::local(
                LOCAL_MODEL,
                json!({ "temperature": 0.7, "top_p": 0.8, "top_k": 20 }),
            ),
            vision: RoleConfig::local(LOCAL_MODEL, exact.clone()),
            secondary: RoleConfig::local(LOCAL_SECONDARY_MODEL, exact),
        }
    }

    /// The settings for one role.
    pub fn role(&self, role: ModelRole) -> &RoleConfig {
        match role {
            ModelRole::Classify => &self.classify,
            ModelRole::Plan => &self.plan,
            ModelRole::Vision => &self.vision,
        }
    }

    fn validate(&self) -> Result<(), ConfigError> {
        let url = self.base_url.as_str();
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return Err(invalid("base_url", "must start with https:// or http://"));
        }
        let mut sections: Vec<(&str, &RoleConfig)> = ModelRole::ALL
            .iter()
            .map(|role| (role.as_str(), self.role(*role)))
            .collect();
        sections.push(("secondary", &self.secondary));
        for (name, settings) in sections {
            if settings.model.trim().is_empty() {
                return Err(invalid(&format!("{name}.model"), "must not be empty"));
            }
            if settings.max_tokens == 0 {
                return Err(invalid(&format!("{name}.max_tokens"), "must be above 0"));
            }
            if settings.timeout_secs == 0 {
                return Err(invalid(&format!("{name}.timeout_secs"), "must be above 0"));
            }
        }
        Ok(())
    }
}

/// A file's value replaces the default, for `extra` the whole map. The default `extra` is
/// for the default model only: another model may refuse or misread those fields.
/// True when `base_url` is on this computer, so nothing sent there leaves it.
pub(super) fn is_on_this_mac(base_url: &str) -> bool {
    let Ok(url) = url::Url::parse(base_url) else {
        return false;
    };
    match url.host() {
        Some(url::Host::Domain(name)) => name == "localhost",
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    }
}

fn merge_role(file: Option<RoleFile>, defaults: RoleConfig) -> RoleConfig {
    let Some(file) = file else {
        return defaults;
    };
    let model = file.model.unwrap_or_else(|| defaults.model.clone());
    let default_extra = if model == defaults.model {
        defaults.extra
    } else {
        Map::new()
    };
    RoleConfig {
        model,
        max_tokens: file.max_tokens.unwrap_or(defaults.max_tokens),
        timeout_secs: file.timeout_secs.unwrap_or(defaults.timeout_secs),
        extra: file.extra.unwrap_or(default_extra),
        max_text_chars: defaults.max_text_chars,
    }
}

/// Line and column only: the toml crate's message can quote the value, which could be a
/// key pasted in the wrong place.
fn parse_error(text: &str, err: &toml::de::Error) -> ConfigError {
    let offset = err.span().map(|span| span.start).unwrap_or(0);
    let (line, column) = line_and_column(text, offset);
    ConfigError::Parse { line, column }
}

/// 1-based line and column of a byte offset.
fn line_and_column(text: &str, offset: usize) -> (usize, usize) {
    let before = text.get(..offset).unwrap_or(text);
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let column = before[line_start..].chars().count() + 1;
    (line, column)
}

/// Fails on the first field anywhere in the tree whose name looks like a secret.
fn reject_secret_fields(table: &toml::Table, prefix: &str) -> Result<(), ConfigError> {
    for (name, value) in table {
        let path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}.{name}")
        };
        let normal = name.to_lowercase().replace('-', "_");
        if SECRET_FIELD_NAMES.contains(&normal.as_str()) {
            return Err(ConfigError::SecretField { field: path });
        }
        reject_secrets_in_value(value, &path)?;
    }
    Ok(())
}

fn reject_secrets_in_value(value: &toml::Value, path: &str) -> Result<(), ConfigError> {
    match value {
        toml::Value::Table(inner) => reject_secret_fields(inner, path),
        toml::Value::Array(items) => {
            for item in items {
                reject_secrets_in_value(item, path)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn invalid(field: &str, problem: &str) -> ConfigError {
    ConfigError::Invalid {
        field: field.to_string(),
        problem: problem.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAKE_KEY: &str = "sk-fake-0123456789abcdef";

    #[test]
    fn defaults_follow_the_model_choice() {
        let config = ProviderConfig::default();
        assert_eq!(config.base_url, "https://api.tokenfactory.nebius.com/v1");
        for role in ModelRole::ALL {
            let settings = config.role(role);
            assert_eq!(settings.model, "deepseek-ai/DeepSeek-V4.1-Flash-1017");
            assert_eq!(settings.max_tokens, 4000);
        }
        for settings in [&config.classify, &config.plan] {
            assert_eq!(settings.timeout_secs, 20);
            assert!(settings.extra.is_empty());
        }
    }

    #[test]
    fn the_local_config_never_leaves_this_mac_and_costs_nothing() {
        let config = ProviderConfig::local();
        assert!(is_on_this_mac(&config.base_url));
        assert!(config.validate().is_ok());
        let prices = crate::pricing::Pricing::bundled().unwrap();
        for settings in [
            &config.classify,
            &config.plan,
            &config.vision,
            &config.secondary,
        ] {
            assert!(settings.model.starts_with("local-"), "{}", settings.model);
            let thinking = &settings.extra["chat_template_kwargs"]["enable_thinking"];
            assert_eq!(thinking, &json!(false));
            assert_eq!(prices.cost_usd(&settings.model, 1000, 1000, 1), Some(0.0));
        }
        assert_eq!(config.plan.extra["temperature"], json!(0.7));
        assert_eq!(config.classify.extra["temperature"], json!(0));
    }

    #[test]
    fn default_vision_has_thinking_off_and_more_time() {
        let vision = ProviderConfig::default().vision;
        assert_eq!(vision.timeout_secs, 60);
        assert_eq!(
            Value::Object(vision.extra),
            json!({"reasoning_effort": "none"})
        );
    }

    #[test]
    fn default_secondary_is_nemotron_with_no_extra_fields() {
        let secondary = ProviderConfig::default().secondary;
        assert_eq!(secondary.model, "nvidia/Nemotron-3.5-Super-VL");
        assert_eq!(secondary.max_tokens, 4000);
        assert_eq!(secondary.timeout_secs, 20);
        // Qwen's `enable_thinking: false` must not be sent to it by accident.
        assert!(secondary.extra.is_empty());
    }

    #[test]
    fn secondary_table_overrides_its_defaults() {
        let text = r#"
            [secondary]
            model = "Example/Other-Model"
            timeout_secs = 60
        "#;
        let secondary = ProviderConfig::from_toml(text).unwrap().secondary;
        assert_eq!(secondary.model, "Example/Other-Model");
        assert_eq!(secondary.timeout_secs, 60);
        // Not set: kept from the default.
        assert_eq!(secondary.max_tokens, 4000);
        assert!(secondary.extra.is_empty());
    }

    #[test]
    fn another_model_does_not_get_the_default_models_extra_fields() {
        let text = "[vision]\nmodel = \"nvidia/Nemotron-3.5-Super-VL\"";
        let vision = ProviderConfig::from_toml(text).unwrap().vision;
        assert_eq!(vision.model, "nvidia/Nemotron-3.5-Super-VL");
        assert!(vision.extra.is_empty());
        // Only `extra` belongs to the model; the role keeps its longer timeout.
        assert_eq!(vision.timeout_secs, 60);
    }

    #[test]
    fn another_model_gets_the_extra_fields_the_file_sets() {
        let text = r#"
            [vision]
            model = "Example/Other-Model"
            extra = { top_k = 5 }
        "#;
        let vision = ProviderConfig::from_toml(text).unwrap().vision;
        assert_eq!(Value::Object(vision.extra), json!({"top_k": 5}));
    }

    #[test]
    fn naming_the_default_model_keeps_its_extra_fields() {
        let text = format!("[vision]\nmodel = \"{DEFAULT_MODEL}\"");
        let vision = ProviderConfig::from_toml(&text).unwrap().vision;
        assert_eq!(vision, RoleConfig::default_for(ModelRole::Vision));
    }

    #[test]
    fn empty_file_gives_the_defaults() {
        assert_eq!(
            ProviderConfig::from_toml("").unwrap(),
            ProviderConfig::default()
        );
    }

    #[test]
    fn missing_file_gives_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = ProviderConfig::path_in(dir.path());
        assert_eq!(path.file_name().unwrap(), "provider.toml");
        assert_eq!(
            ProviderConfig::load(&path).unwrap(),
            ProviderConfig::default()
        );
    }

    #[test]
    fn file_on_disk_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = ProviderConfig::path_in(dir.path());
        std::fs::write(&path, "[vision]\nmax_tokens = 3000\n").unwrap();
        let config = ProviderConfig::load(&path).unwrap();
        assert_eq!(config.vision.max_tokens, 3000);
    }

    #[test]
    fn unreadable_path_is_a_read_error() {
        // A folder where the file should be: exists, but can't be read as text.
        let dir = tempfile::tempdir().unwrap();
        let err = ProviderConfig::load(dir.path()).unwrap_err();
        assert!(matches!(err, ConfigError::Read { .. }), "{err:?}");
    }

    #[test]
    fn set_fields_override_and_the_rest_keep_defaults() {
        let text = r#"
            base_url = "https://example.test/v1"

            [classify]
            model = "nvidia/Nemotron-3.5-Super-VL"
            timeout_secs = 45
        "#;
        let config = ProviderConfig::from_toml(text).unwrap();
        assert_eq!(config.base_url, "https://example.test/v1");
        assert_eq!(config.classify.model, "nvidia/Nemotron-3.5-Super-VL");
        assert_eq!(config.classify.timeout_secs, 45);
        // Not set in the file: still the default.
        assert_eq!(config.classify.max_tokens, 4000);
        assert_eq!(config.plan, RoleConfig::default_for(ModelRole::Plan));
        assert_eq!(config.vision, RoleConfig::default_for(ModelRole::Vision));
    }

    #[test]
    fn nested_extra_fields_reach_the_request_unchanged() {
        let text = r#"
            [classify.extra.chat_template_kwargs]
            enable_thinking = false
        "#;
        let config = ProviderConfig::from_toml(text).unwrap();
        let request = config
            .role(ModelRole::Classify)
            .request(vec![Message::user("hi")]);
        assert_eq!(
            Value::Object(request.extra),
            json!({"chat_template_kwargs": {"enable_thinking": false}})
        );
        assert_eq!(request.model, "deepseek-ai/DeepSeek-V4.1-Flash-1017");
        assert_eq!(request.max_tokens, Some(4000));
        assert_eq!(request.messages.len(), 1);
        assert_eq!(request.timeout_secs, Some(20));
    }

    #[test]
    fn secret_fields_are_rejected_anywhere_with_their_path() {
        let cases = [
            (format!("api_key = \"{FAKE_KEY}\""), "api_key"),
            (format!("API_KEY = \"{FAKE_KEY}\""), "API_KEY"),
            (format!("Api-Key = \"{FAKE_KEY}\""), "Api-Key"),
            (format!("[plan]\nToken = \"{FAKE_KEY}\""), "plan.Token"),
            (format!("[vision]\nkey = \"{FAKE_KEY}\""), "vision.key"),
            (
                format!("[classify.extra]\nauthorization = \"Bearer {FAKE_KEY}\""),
                "classify.extra.authorization",
            ),
            (
                format!("[secondary.extra.headers]\nAUTHORIZATION = \"{FAKE_KEY}\""),
                "secondary.extra.headers.AUTHORIZATION",
            ),
            (
                format!("[classify.extra]\nlist = [{{ apikey = \"{FAKE_KEY}\" }}]"),
                "classify.extra.list.apikey",
            ),
        ];
        for (text, field) in cases {
            let err = ProviderConfig::from_toml(&text).unwrap_err();
            match &err {
                ConfigError::SecretField { field: got } => assert_eq!(got, field),
                other => panic!("{text}: expected SecretField, got {other:?}"),
            }
            assert!(!err.to_string().contains(FAKE_KEY), "{err}");
            assert!(err.to_string().contains("Keychain"), "{err}");
        }
    }

    #[test]
    fn names_that_only_contain_key_or_token_are_allowed() {
        // `max_tokens` holds "token" and must stay valid; so must extra fields like these.
        let text = r#"
            [classify]
            max_tokens = 100
            [classify.extra]
            top_k = 5
            keyword = "x"
        "#;
        let config = ProviderConfig::from_toml(text).unwrap();
        assert_eq!(config.classify.max_tokens, 100);
    }

    #[test]
    fn parse_errors_give_line_and_column_but_never_the_text() {
        // A key pasted with no quotes: malformed TOML on line 3.
        let text = format!("[classify]\nmodel = \"m\"\nsecret_value = {FAKE_KEY}\n");
        let err = ProviderConfig::from_toml(&text).unwrap_err();
        assert!(matches!(err, ConfigError::Parse { line: 3, .. }), "{err:?}");
        assert!(!err.to_string().contains("sk-fake"), "{err}");
        assert!(!format!("{err:?}").contains("sk-fake"), "{err:?}");
    }

    #[test]
    fn type_errors_never_echo_the_value() {
        // A key in a field that expects a number: serde's message would quote it.
        let text = format!("[vision]\nmax_tokens = \"{FAKE_KEY}\"\n");
        let err = ProviderConfig::from_toml(&text).unwrap_err();
        assert!(matches!(err, ConfigError::Parse { line: 2, .. }), "{err:?}");
        assert!(!err.to_string().contains("sk-fake"), "{err}");
    }

    #[test]
    fn unknown_fields_are_a_parse_error_at_their_line() {
        let err = ProviderConfig::from_toml("[plan]\nmax_token = 10").unwrap_err();
        assert!(matches!(err, ConfigError::Parse { line: 2, .. }), "{err:?}");
    }

    #[test]
    fn line_and_column_are_one_based() {
        assert_eq!(line_and_column("abc", 0), (1, 1));
        assert_eq!(line_and_column("ab\ncd", 4), (2, 2));
    }

    #[test]
    fn bad_values_are_rejected_with_the_field_name() {
        let cases = [
            ("base_url = \"api.example.test\"", "base_url"),
            ("[classify]\nmodel = \" \"", "classify.model"),
            ("[plan]\nmax_tokens = 0", "plan.max_tokens"),
            ("[vision]\ntimeout_secs = 0", "vision.timeout_secs"),
            ("[secondary]\nmodel = \"\"", "secondary.model"),
        ];
        for (text, field) in cases {
            let err = ProviderConfig::from_toml(text).unwrap_err();
            match err {
                ConfigError::Invalid { field: got, .. } => assert_eq!(got, field),
                other => panic!("{text}: expected Invalid, got {other:?}"),
            }
        }
    }

    #[test]
    fn role_names_match_the_toml_tables() {
        let names: Vec<&str> = ModelRole::ALL.iter().map(|r| r.as_str()).collect();
        assert_eq!(names, ["classify", "plan", "vision"]);
    }

    #[test]
    fn only_a_model_on_this_computer_counts_as_local() {
        for local in [
            "http://127.0.0.1:8089/v1",
            "http://localhost:8089/v1",
            "http://[::1]/v1",
        ] {
            assert!(is_on_this_mac(local), "{local}");
        }
        for remote in [
            "https://api.tokenfactory.nebius.com/v1",
            "https://localhost.example.com/v1",
            "https://127.0.0.1@example.com/v1",
        ] {
            assert!(!is_on_this_mac(remote), "{remote}");
        }
    }
}
