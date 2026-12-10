//! The app's own settings (spec §6 Settings): the folders the user added and the owner
//! profile. Stored as `app.toml` in the app data folder, next to the index database.
//!
//! The API key is not here: it stays in macOS Keychain (spec §11), set outside the app.
//! Provider settings stay in core's `config.toml`, which this file never touches.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

/// Folder inside the platform data folder (`~/Library/Application Support` on macOS).
/// Same name as the CLI's, so both use one index database.
pub const APP_DIR_NAME: &str = "ai-doc-manager";
const SETTINGS_FILE_NAME: &str = "app.toml";
const DB_FILE_NAME: &str = "index.sqlite";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
// A field missing from the file (an older version wrote it) takes its default.
#[serde(default)]
pub struct Settings {
    /// Every folder the user added, canonical. Each re-index gets the whole list: core
    /// removes rows outside the roots it is given.
    pub folders: Vec<PathBuf>,
    pub owner_name: String,
    /// Other spellings of the owner's name (maiden name, short first name).
    pub owner_aliases: Vec<String>,
    /// The user has seen and accepted the first-run notice that documents are sent to the
    /// model provider (spec §11), so it is not shown again.
    pub provider_notice_acknowledged: bool,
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

    /// Writes the settings file. Writes a temporary file first and renames it over the old
    /// one, so a crash mid-write never leaves a half-written file.
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let text = toml::to_string(self).context("cannot encode settings")?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text).with_context(|| format!("cannot write {}", tmp.display()))?;
        std::fs::rename(&tmp, path).with_context(|| format!("cannot write {}", path.display()))
    }
}

/// Splits the aliases box ("Alex Ex, Alexandra Example") into names, dropping blanks.
pub fn parse_aliases(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|alias| !alias.is_empty())
        .map(str::to_string)
        .collect()
}

/// The app data folder, created if needed.
pub fn app_dir() -> anyhow::Result<PathBuf> {
    let data_dir = dirs::data_dir().context("cannot find the app data folder")?;
    let app_dir = data_dir.join(APP_DIR_NAME);
    std::fs::create_dir_all(&app_dir)
        .with_context(|| format!("cannot create {}", app_dir.display()))?;
    Ok(app_dir)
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
            owner_aliases: vec!["Alex Ex".into(), "Alexandra Example".into()],
            provider_notice_acknowledged: true,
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
        assert!(settings.owner_aliases.is_empty());
        // An older file has no answer stored: the notice shows.
        assert!(!settings.provider_notice_acknowledged);
    }

    #[test]
    fn a_broken_file_is_an_error_naming_it() {
        let dir = TempDir::new().unwrap();
        let path = settings_path(dir.path());
        std::fs::write(&path, "folders = 3").unwrap();

        let err = Settings::load(&path).unwrap_err();

        assert!(err.to_string().contains("app.toml"));
    }

    #[test]
    fn aliases_are_split_on_commas_and_trimmed() {
        assert_eq!(
            parse_aliases(" Alex Ex ,, Alexandra Example,"),
            vec!["Alex Ex".to_string(), "Alexandra Example".to_string()]
        );
        assert!(parse_aliases("  ").is_empty());
    }
}
