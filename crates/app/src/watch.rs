//! Watches the added folders through macOS FSEvents while the app is open. It only says
//! "something changed": what changed is found by comparing the folders with the index.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use async_channel::{Receiver, Sender};
use doc_packer_core::index::has_supported_extension;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};

/// Room for one signal: a second one waiting would say nothing new.
pub fn signal() -> (Sender<()>, Receiver<()>) {
    async_channel::bounded(1)
}

/// Starts watching `folders`; it ends when the returned watcher is dropped. Blocking: call
/// it on a background thread. `own_dirs` are the app's data and cache folders.
pub fn watch(
    folders: &[PathBuf],
    own_dirs: Vec<PathBuf>,
    changed: Sender<()>,
) -> anyhow::Result<RecommendedWatcher> {
    let roots = folders.to_vec();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
        let relevant = match event {
            Ok(event) => is_relevant(&event, &roots, &own_dirs),
            // Events may be lost, so look at the folders to be safe.
            Err(_) => true,
        };
        if relevant {
            // Full means a signal is already waiting.
            let _ = changed.try_send(());
        }
    })
    .context("cannot watch the added folders")?;
    for folder in folders {
        // A folder on an unplugged drive can't be watched; the others still are, and it is
        // tried again when the user comes back to the app.
        let _ = watcher.watch(folder, RecursiveMode::Recursive);
    }
    Ok(watcher)
}

fn is_relevant(event: &Event, roots: &[PathBuf], own_dirs: &[PathBuf]) -> bool {
    if event.need_rescan() || event.paths.is_empty() {
        return true;
    }
    if matches!(event.kind, EventKind::Access(_)) {
        return false;
    }
    event
        .paths
        .iter()
        .any(|path| may_hold_documents(path, roots, own_dirs))
}

/// Drops the common noise, so a busy folder does not cause a check every moment. When in
/// doubt it says yes: a folder renamed or deleted gives one event with only its own path.
fn may_hold_documents(path: &Path, roots: &[PathBuf], own_dirs: &[PathBuf]) -> bool {
    // Checking writes nothing there, but SQLite's own temporary files would set off the next check.
    if own_dirs.iter().any(|dir| path.starts_with(dir)) {
        return false;
    }
    let inside = roots.iter().find_map(|root| path.strip_prefix(root).ok());
    if inside.is_some_and(|rest| rest.iter().any(is_hidden_name)) {
        return false;
    }
    has_supported_extension(path) || !path.is_file()
}

/// The same names the index walk skips.
fn is_hidden_name(name: &OsStr) -> bool {
    let name = name.as_encoded_bytes();
    name.starts_with(b".") || name.starts_with(b"~$")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    #[test]
    fn noise_is_dropped_and_folders_are_kept() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().to_path_buf();
        fs::write(root.join("notes.txt"), b"text").unwrap();
        fs::create_dir(root.join("scans")).unwrap();
        let own = root.join("app-data");
        let check = |rel: &str| {
            may_hold_documents(
                &root.join(rel),
                std::slice::from_ref(&root),
                std::slice::from_ref(&own),
            )
        };

        assert!(check("passport.pdf"));
        assert!(check("scans"));
        assert!(check("deleted-folder"));
        assert!(!check("notes.txt"));
        assert!(!check(".DS_Store"));
        assert!(!check(".git/a.pdf"));
        assert!(!check("~$lease.pdf"));
        assert!(!check("app-data/index.sqlite-journal"));
    }

    #[test]
    fn a_new_file_gives_a_signal_even_when_another_folder_is_missing() {
        let dir = TempDir::new().unwrap();
        // FSEvents reports real paths, and macOS temp folders sit behind a symlink.
        let root = fs::canonicalize(dir.path()).unwrap();
        let (tx, rx) = signal();
        let folders = [root.join("missing"), root.clone()];
        let _watcher = watch(&folders, Vec::new(), tx).unwrap();

        let started = Instant::now();
        let mut count = 0;
        while rx.try_recv().is_err() {
            assert!(started.elapsed() < Duration::from_secs(20), "no signal");
            // Written again each time: the stream may start a moment after `watch` returns.
            count += 1;
            fs::write(root.join(format!("{count}.pdf")), b"synthetic").unwrap();
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}
