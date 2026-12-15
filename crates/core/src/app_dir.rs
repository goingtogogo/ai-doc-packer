//! The app's own data folder (index, settings, provider config), shared by the CLI and the
//! app. Never a user folder.

use std::path::{Path, PathBuf};

/// Folder inside the platform data folder (`~/Library/Application Support` on macOS).
pub const APP_DIR_NAME: &str = "ai-doc-packer";
/// The name before the rename to doc packer; an existing index there is moved over once.
pub const OLD_APP_DIR_NAME: &str = "ai-doc-manager";

#[derive(Debug, thiserror::Error)]
pub enum AppDirError {
    #[error(
        "cannot move the old data folder {} to {}; the old folder is left as it was",
        old.display(),
        new.display()
    )]
    Move {
        old: PathBuf,
        new: PathBuf,
        source: std::io::Error,
    },
    #[error("cannot create the data folder {}", path.display())]
    Create {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// The app folder inside `data_dir`, created if needed. If only the old folder exists, it
/// is renamed to the new name; if both exist, the new one wins and the old one is left alone.
pub fn resolve(data_dir: &Path) -> Result<PathBuf, AppDirError> {
    let new = data_dir.join(APP_DIR_NAME);
    let old = data_dir.join(OLD_APP_DIR_NAME);
    // Check first: on Unix a rename onto an empty folder would replace it.
    if !new.exists() && old.is_dir() {
        move_old(&old, &new)?;
    }
    std::fs::create_dir_all(&new).map_err(|source| AppDirError::Create {
        path: new.clone(),
        source,
    })?;
    Ok(new)
}

/// Renames the old folder. If the rename fails but the new folder is there and the old one
/// gone, another process (the app or the CLI) did the move first, so that is success.
fn move_old(old: &Path, new: &Path) -> Result<(), AppDirError> {
    match std::fs::rename(old, new) {
        Ok(()) => Ok(()),
        Err(_) if new.is_dir() && !old.exists() => Ok(()),
        Err(source) => Err(AppDirError::Move {
            old: old.to_path_buf(),
            new: new.to_path_buf(),
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn old_only_is_moved_to_the_new_name() {
        let data = TempDir::new().unwrap();
        let old = data.path().join(OLD_APP_DIR_NAME);
        fs::create_dir(&old).unwrap();
        fs::write(old.join("index.sqlite"), b"old index").unwrap();

        let dir = resolve(data.path()).unwrap();

        assert_eq!(dir, data.path().join(APP_DIR_NAME));
        assert_eq!(fs::read(dir.join("index.sqlite")).unwrap(), b"old index");
        assert!(!old.exists());
    }

    #[test]
    fn new_only_is_used_as_is() {
        let data = TempDir::new().unwrap();
        let new = data.path().join(APP_DIR_NAME);
        fs::create_dir(&new).unwrap();
        fs::write(new.join("index.sqlite"), b"new index").unwrap();

        let dir = resolve(data.path()).unwrap();

        assert_eq!(dir, new);
        assert_eq!(fs::read(dir.join("index.sqlite")).unwrap(), b"new index");
        assert!(!data.path().join(OLD_APP_DIR_NAME).exists());
    }

    #[test]
    fn both_uses_the_new_one_and_leaves_the_old_one_alone() {
        let data = TempDir::new().unwrap();
        let old = data.path().join(OLD_APP_DIR_NAME);
        let new = data.path().join(APP_DIR_NAME);
        fs::create_dir(&old).unwrap();
        fs::create_dir(&new).unwrap();
        fs::write(old.join("index.sqlite"), b"old index").unwrap();
        fs::write(new.join("index.sqlite"), b"new index").unwrap();

        let dir = resolve(data.path()).unwrap();

        assert_eq!(dir, new);
        assert_eq!(fs::read(dir.join("index.sqlite")).unwrap(), b"new index");
        assert_eq!(fs::read(old.join("index.sqlite")).unwrap(), b"old index");
    }

    #[test]
    fn neither_creates_the_new_folder() {
        let data = TempDir::new().unwrap();

        let dir = resolve(data.path()).unwrap();

        assert!(dir.is_dir());
        assert_eq!(dir, data.path().join(APP_DIR_NAME));
        assert!(!data.path().join(OLD_APP_DIR_NAME).exists());
    }

    #[test]
    fn a_move_done_by_another_process_is_success() {
        let data = TempDir::new().unwrap();
        let old = data.path().join(OLD_APP_DIR_NAME);
        let new = data.path().join(APP_DIR_NAME);
        fs::create_dir(&new).unwrap();

        move_old(&old, &new).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_move_is_an_error_and_leaves_the_old_folder() {
        use std::os::unix::fs::PermissionsExt;
        let data = TempDir::new().unwrap();
        let old = data.path().join(OLD_APP_DIR_NAME);
        fs::create_dir(&old).unwrap();
        fs::write(old.join("index.sqlite"), b"old index").unwrap();
        fs::set_permissions(data.path(), fs::Permissions::from_mode(0o555)).unwrap();

        let result = resolve(data.path());

        fs::set_permissions(data.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let err = result.unwrap_err();
        assert!(matches!(err, AppDirError::Move { .. }));
        let message = err.to_string();
        assert!(message.contains(OLD_APP_DIR_NAME) && message.contains(APP_DIR_NAME));
        assert_eq!(fs::read(old.join("index.sqlite")).unwrap(), b"old index");
        assert!(!data.path().join(APP_DIR_NAME).exists());
    }

    #[test]
    fn an_empty_new_folder_still_wins_over_the_old_one() {
        let data = TempDir::new().unwrap();
        let old = data.path().join(OLD_APP_DIR_NAME);
        fs::create_dir(&old).unwrap();
        fs::write(old.join("index.sqlite"), b"old index").unwrap();
        fs::create_dir(data.path().join(APP_DIR_NAME)).unwrap();

        resolve(data.path()).unwrap();

        assert_eq!(fs::read(old.join("index.sqlite")).unwrap(), b"old index");
    }
}
