//! Qwen's files for "On this Mac" (ADR 0012): which are here, downloading one, and removing
//! what was downloaded. Everything blocks, so call it on a background thread.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rig_reqwest::reqwest::{self, header};
use sha2::{Digest as _, Sha256};

use crate::provider::{run_to_end, unless};

mod disk;
#[cfg(test)]
mod tests;

pub use disk::{SPARE_BYTES, check_space};

/// Always this commit: another copy with the same name can be a different file.
const QWEN_URL: &str = "https://huggingface.co/lmstudio-community/Qwen3.5-4B-GGUF/resolve/f9f88ac3e234be915e23811a6d28ea287bdb927e";

/// A server silent for this long counts as a lost connection.
const SILENCE_LIMIT: Duration = Duration::from_secs(30);

const READ_BUFFER_BYTES: usize = 1024 * 1024;

/// A file the app can download, and how to know it is the one we tested.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelFile {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// 64 lower-case hex characters.
    pub sha256: String,
}

/// The two files Qwen needs: the model, and the part that reads pictures.
pub fn qwen_files() -> Vec<ModelFile> {
    let file = |name: &str, size, sha256: &str| ModelFile {
        name: name.to_string(),
        url: format!("{QWEN_URL}/{name}"),
        size,
        sha256: sha256.to_string(),
    };
    vec![
        file(
            "Qwen3.5-4B-Q4_K_M.gguf",
            2_707_513_696,
            "25082a7dd3776cc3c741c6347d3bd04523f05796607b3fbc32fa3a25dfa1418c",
        ),
        file(
            "mmproj-Qwen3.5-4B-BF16.gguf",
            675_568_768,
            "ae08d9d7eceb8f2d0672d61b5e6aa78b611f2942b55ed71d21414980cc454b91",
        ),
    ]
}

/// Where the files can be.
#[derive(Debug, Clone)]
pub struct ModelFolders {
    /// The app's own folder. The only one it writes to or deletes from.
    pub downloads: PathBuf,
    /// Files the user put there by hand. Only ever read.
    pub user: PathBuf,
}

impl ModelFolders {
    /// `app_dir` is the app's data folder (`app_dir::resolve`), `home` the user's home folder.
    pub fn new(app_dir: &Path, home: &Path) -> ModelFolders {
        ModelFolders {
            downloads: app_dir.join("qwen"),
            user: home.join("models/Qwen3.5-4B-GGUF"),
        }
    }

    fn downloaded(&self, file: &ModelFile) -> PathBuf {
        self.downloads.join(&file.name)
    }

    fn part(&self, file: &ModelFile) -> PathBuf {
        self.downloads.join(format!("{}.part", file.name))
    }

    /// If the folder were a link to `~/models`, the app would write to and delete the user's files.
    fn check_downloads(&self) -> Result<(), ModelFileError> {
        if self.downloads.is_symlink() {
            return Err(ModelFileError::FolderIsLink);
        }
        Ok(())
    }
}

/// No variant holds a path or an address, so all are safe to log.
#[derive(Debug, thiserror::Error)]
pub enum ModelFileError {
    /// The half file stays, and the next download continues it.
    #[error("stopped")]
    Stopped,
    /// The half file stays, and the next download continues it.
    #[error("the connection was lost")]
    NoConnection,
    /// The half file stays.
    #[error("the server did not send the file (status {status})")]
    Refused { status: u16 },
    /// The wrong download is already deleted, so the next one starts from zero.
    #[error("the download was damaged")]
    Damaged,
    #[error("{needed} bytes must be free, and {free} are")]
    TooLittleSpace { needed: u64, free: u64 },
    /// The disk filled up during the download. The half file stays.
    #[error("the disk is full")]
    DiskFull,
    #[error("this file is already being downloaded")]
    AlreadyRunning,
    #[error("the app's folder for Qwen is a link to another folder")]
    FolderIsLink,
    #[error("I/O error: {0}")]
    Io(io::Error),
}

impl From<io::Error> for ModelFileError {
    fn from(err: io::Error) -> ModelFileError {
        match err.kind() {
            io::ErrorKind::StorageFull => ModelFileError::DiskFull,
            _ => ModelFileError::Io(err),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Here(PathBuf),
    Missing { bytes_left: u64 },
}

/// Where `file` is on this Mac. Reads a file of the user's to the end to check it, which takes
/// about 11 seconds for both, so keep the answer.
pub fn find(
    file: &ModelFile,
    folders: &ModelFolders,
    stop: &AtomicBool,
) -> Result<Place, ModelFileError> {
    let downloaded = folders.downloaded(file);
    // No checksum here: a download gets this name only after its checksum matched.
    if folders.check_downloads().is_ok() && plain_size(&downloaded) == Some(file.size) {
        return Ok(Place::Here(downloaded));
    }
    let users = folders.user.join(&file.name);
    match is_tested_file(file, &users, stop) {
        Ok(true) => return Ok(Place::Here(users)),
        Err(ModelFileError::Stopped) => return Err(ModelFileError::Stopped),
        // Another file, or one we can't read: the app needs its own download.
        Ok(false) | Err(_) => {}
    }
    let bytes_left = match plain_size(&folders.part(file)) {
        Some(have) if have <= file.size => file.size - have,
        _ => file.size,
    };
    Ok(Place::Missing { bytes_left })
}

/// How much is left to download for all of `places` together.
pub fn bytes_left(places: &[Place]) -> u64 {
    places
        .iter()
        .map(|place| match place {
            Place::Here(_) => 0,
            Place::Missing { bytes_left } => *bytes_left,
        })
        .sum()
}

/// Downloads `file`, or the rest of it, and returns where it is. `on_progress` often gets the
/// bytes of this file that are here so far; the number drops if the server starts again.
pub fn download(
    file: &ModelFile,
    folders: &ModelFolders,
    stop: &AtomicBool,
    on_progress: &mut dyn FnMut(u64),
) -> Result<PathBuf, ModelFileError> {
    download_within(SILENCE_LIMIT, file, folders, stop, on_progress)
}

fn download_within(
    silence_limit: Duration,
    file: &ModelFile,
    folders: &ModelFolders,
    stop: &AtomicBool,
    on_progress: &mut dyn FnMut(u64),
) -> Result<PathBuf, ModelFileError> {
    folders.check_downloads()?;
    fs::create_dir_all(&folders.downloads)?;
    let downloaded = folders.downloaded(file);
    if plain_size(&downloaded) == Some(file.size) {
        return Ok(downloaded);
    }

    let part_path = folders.part(file);
    let mut part = open_part(&part_path)?;
    // Pause and a quick Continue could overlap, and two writers would mix up the file.
    part.try_lock().map_err(|err| match err {
        TryLockError::WouldBlock => ModelFileError::AlreadyRunning,
        TryLockError::Error(err) => err.into(),
    })?;

    let complete = complete_part(silence_limit, file, &mut part, stop, on_progress)
        .and_then(|()| is_tested_file(file, &part_path, stop));
    match complete {
        Ok(true) => {}
        Ok(false) | Err(ModelFileError::Damaged) => {
            fs::remove_file(&part_path)?;
            return Err(ModelFileError::Damaged);
        }
        Err(err) => return Err(err),
    }
    // The real name means "checked", so the bytes must be on the disk before it.
    part.sync_all()?;
    fs::rename(&part_path, &downloaded)?;
    Ok(downloaded)
}

/// Deletes what the app downloaded of `files`, half files too. Stop the download first.
pub fn remove(files: &[ModelFile], folders: &ModelFolders) -> Result<(), ModelFileError> {
    folders.check_downloads()?;
    for file in files {
        for path in [folders.downloaded(file), folders.part(file)] {
            // A link or a folder with this name is not from the app, so it stays.
            if plain_size(&path).is_some() {
                fs::remove_file(path)?;
            }
        }
    }
    Ok(())
}

/// Whether `path` is the file we tested: first its size, then its whole content.
fn is_tested_file(
    file: &ModelFile,
    path: &Path,
    stop: &AtomicBool,
) -> Result<bool, ModelFileError> {
    let metadata = fs::metadata(path)?;
    if !metadata.is_file() || metadata.len() != file.size {
        return Ok(false);
    }
    Ok(sha256_of(path, stop)? == file.sha256)
}

fn sha256_of(path: &Path, stop: &AtomicBool) -> Result<String, ModelFileError> {
    let mut source = File::open(path)?;
    let mut hasher = Sha256::new();
    // In pieces: the whole file would fill the memory.
    let mut buffer = vec![0; READ_BUFFER_BYTES];
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(ModelFileError::Stopped);
        }
        let count = source.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    let digest = hasher.finalize();
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The size of a plain file, or `None` for a link, a folder or nothing.
fn plain_size(path: &Path) -> Option<u64> {
    let metadata = fs::symlink_metadata(path).ok()?;
    metadata.is_file().then_some(metadata.len())
}

/// Opens the half file to write at its end. Never through a link, which could lead to a file
/// of the user's.
fn open_part(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

/// Downloads what `part` still needs to reach the full size.
fn complete_part(
    silence_limit: Duration,
    file: &ModelFile,
    part: &mut File,
    stop: &AtomicBool,
    on_progress: &mut dyn FnMut(u64),
) -> Result<(), ModelFileError> {
    let have = part.metadata()?.len();
    if have == file.size {
        return Ok(());
    }
    if have > file.size {
        part.set_len(0)?;
    }
    // Not the provider's client: that one follows no redirects, and Hugging Face needs one.
    let client = reqwest::Client::builder()
        .connect_timeout(silence_limit)
        .read_timeout(silence_limit)
        .build()
        .map_err(|_| io::Error::other("cannot start the HTTP client"))?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    run_to_end(runtime, fetch_rest(&client, file, part, stop, on_progress))
}

async fn fetch_rest(
    client: &reqwest::Client,
    file: &ModelFile,
    part: &mut File,
    stop: &AtomicBool,
    on_progress: &mut dyn FnMut(u64),
) -> Result<(), ModelFileError> {
    let mut have = part.metadata()?.len();
    let mut request = client.get(&file.url);
    if have > 0 {
        request = request.header(header::RANGE, format!("bytes={have}-"));
    }
    let mut reply = wait_for(request.send(), stop).await?;
    match reply.status().as_u16() {
        // The whole file, also when we asked for the rest.
        200 => {
            // Checked before the half file is emptied: this reply can't be our file.
            if reply.content_length().is_some_and(|size| size != file.size) {
                return Err(ModelFileError::Refused { status: 200 });
            }
            part.set_len(0)?;
            have = 0;
        }
        206 if continues_at(&reply, have) => {}
        // Our half file does not fit the server's file. Kept, it would fail every time.
        206 | 416 => return Err(ModelFileError::Damaged),
        status => return Err(ModelFileError::Refused { status }),
    }
    on_progress(have);
    while let Some(bytes) = wait_for(reply.chunk(), stop).await? {
        have += bytes.len() as u64;
        if have > file.size {
            return Err(ModelFileError::Damaged);
        }
        part.write_all(&bytes)?;
        on_progress(have);
    }
    if have < file.size {
        return Err(ModelFileError::NoConnection);
    }
    Ok(())
}

/// Whether the server sends the rest from byte `have` on, as we asked.
fn continues_at(reply: &reqwest::Response, have: u64) -> bool {
    reply
        .headers()
        .get(header::CONTENT_RANGE)
        .and_then(|range| range.to_str().ok())
        .is_some_and(|range| range.starts_with(&format!("bytes {have}-")))
}

/// Waits for the server, but not after a stop.
async fn wait_for<T>(
    work: impl Future<Output = reqwest::Result<T>>,
    stop: &AtomicBool,
) -> Result<T, ModelFileError> {
    match unless(|| stop.load(Ordering::Relaxed), work).await {
        None => Err(ModelFileError::Stopped),
        Some(Ok(value)) => Ok(value),
        // Its own text is dropped: it can hold the address.
        Some(Err(_)) => Err(ModelFileError::NoConnection),
    }
}
