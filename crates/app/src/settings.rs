//! The app's settings (`app.toml`): added folders, the owner's name, the AI model and the background. The API key stays
//! in Keychain, and core's provider config is never touched here.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

const SETTINGS_FILE_NAME: &str = "app.toml";
const DB_FILE_NAME: &str = "index.sqlite";

/// Which AI model reads the documents and answers in the chat.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelChoice {
    /// DeepSeek at Nebius, or what `provider.toml` says.
    #[default]
    Hosted,
    /// Qwen, started by the app (`local_model`).
    ThisMac,
}

/// The steps before the documents show (spec §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingStep {
    Folder,
    Name,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
// A field missing from the file (an older version wrote it) takes its default.
#[serde(default)]
pub struct Settings {
    /// Every folder the user added, canonical. Each re-index gets the whole list: core
    /// removes rows outside the roots it is given.
    pub folders: Vec<PathBuf>,
    pub owner_name: String,
    /// The name step is not done yet. In the file only until then, so a file from before the
    /// onboarding never starts it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub onboarding: bool,
    pub model: ModelChoice,
    /// The user has seen and accepted the first-run notice that documents are sent to the
    /// model provider (spec §11), so it is not shown again.
    pub provider_notice_acknowledged: bool,
    /// The background sliders, in percent; `None` keeps the design tokens' value.
    pub background_colour: Option<u8>,
    pub background_grain: Option<u8>,
}

impl Settings {
    /// Reads the settings file. A missing file gives empty settings: a fresh install has none.
    pub fn load(path: &Path) -> anyhow::Result<Settings> {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text)
                .with_context(|| format!("cannot read settings {}", path.display())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
            Err(err) => {
                Err(err).with_context(|| format!("cannot read settings {}", path.display()))
            }
        }
    }

    /// The first step the user has not done; `None` once the onboarding is over.
    pub fn onboarding_step(&self) -> Option<OnboardingStep> {
        if self.folders.is_empty() {
            Some(OnboardingStep::Folder)
        } else if self.onboarding {
            Some(OnboardingStep::Name)
        } else {
            None
        }
    }

    /// Writes the settings file. Writes a temporary file first and renames it over the old
    /// one, so a crash mid-write never leaves a half-written file.
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let text = toml::to_string(self).context("cannot encode settings")?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text).with_context(|| format!("cannot write {}", tmp.display()))?;
        std::fs::rename(&tmp, path).with_context(|| format!("cannot write {}", path.display()))
    }
}

/// The app data folder, created if needed.
pub fn app_dir() -> anyhow::Result<PathBuf> {
    let data_dir = dirs::data_dir().context("cannot find the app data folder")?;
    // Same folder as the CLI's, so both use one index database.
    Ok(doc_packer_core::app_dir::resolve(&data_dir)?)
}

pub fn settings_path(app_dir: &Path) -> PathBuf {
    app_dir.join(SETTINGS_FILE_NAME)
}

pub fn db_path(app_dir: &Path) -> PathBuf {
    app_dir.join(DB_FILE_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn missing_file_gives_empty_settings() {
        let dir = TempDir::new().unwrap();
        let settings = Settings::load(&dir.path().join("app.toml")).unwrap();
        assert_eq!(settings, Settings::default());
    }

    #[test]
    fn save_then_load_gives_the_same_settings() {
        let dir = TempDir::new().unwrap();
        let path = settings_path(dir.path());
        let settings = Settings {
            folders: vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")],
            owner_name: "Alex Example".into(),
            onboarding: true,
            model: ModelChoice::ThisMac,
            provider_notice_acknowledged: true,
            background_colour: Some(62),
            background_grain: Some(0),
        };

        settings.save(&path).unwrap();
        // Saving twice replaces the file rather than failing on the leftover temp name.
        settings.save(&path).unwrap();

        assert_eq!(Settings::load(&path).unwrap(), settings);
        assert!(!path.with_extension("toml.tmp").exists());
    }

    #[test]
    fn missing_fields_take_defaults() {
        let dir = TempDir::new().unwrap();
        let path = settings_path(dir.path());
        std::fs::write(&path, "owner_name = \"Alex Example\"\n").unwrap();

        let settings = Settings::load(&path).unwrap();

        assert_eq!(settings.owner_name, "Alex Example");
        assert!(settings.folders.is_empty());
        assert_eq!(settings.background_colour, None);
        assert_eq!(settings.model, ModelChoice::Hosted);
        // An older file has no answer stored: the notice shows.
        assert!(!settings.provider_notice_acknowledged);
    }

    #[test]
    fn a_file_from_before_the_onboarding_never_starts_it() {
        let dir = TempDir::new().unwrap();
        let path = settings_path(dir.path());
        std::fs::write(&path, "folders = [\"/docs\"]\nowner_name = \"\"\n").unwrap();

        let settings = Settings::load(&path).unwrap();

        assert_eq!(settings.onboarding_step(), None);
        settings.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("onboarding"), "{text}");
    }

    #[test]
    fn a_broken_file_is_an_error_naming_it() {
        let dir = TempDir::new().unwrap();
        let path = settings_path(dir.path());
        std::fs::write(&path, "folders = 3").unwrap();

        let err = Settings::load(&path).unwrap_err();

        assert!(err.to_string().contains("app.toml"));
    }
}
