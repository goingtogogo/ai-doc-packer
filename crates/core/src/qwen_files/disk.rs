//! Is there room for the download (ADR 0012, part 5)?

use std::io;
use std::path::Path;

use super::{ModelFileError, ModelFolders};

/// Must stay free after the download: 1 GB, counted as Finder does.
pub const SPARE_BYTES: u64 = 1_000_000_000;

/// Checks the disk of the download folder for `bytes_left` plus [`SPARE_BYTES`].
pub fn check_space(folders: &ModelFolders, bytes_left: u64) -> Result<(), ModelFileError> {
    // Before the first download the folder is not there yet, but its parent is on the same disk.
    let existing = folders
        .downloads
        .ancestors()
        .find(|dir| dir.exists())
        .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
    compare(bytes_left, free_bytes(existing)?)
}

pub(super) fn compare(bytes_left: u64, free: u64) -> Result<(), ModelFileError> {
    let needed = bytes_left + SPARE_BYTES;
    if free < needed {
        return Err(ModelFileError::TooLittleSpace { needed, free });
    }
    Ok(())
}

/// What macOS can make free for something the user asked for. It counts files macOS would
/// clear by itself, so it can be more than what is empty now.
#[cfg(target_os = "macos")]
fn free_bytes(dir: &Path) -> io::Result<u64> {
    use objc2_foundation::{NSNumber, NSURL, NSURLVolumeAvailableCapacityForImportantUsageKey};

    let url = NSURL::from_directory_path(dir)
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut value = None;
    // SAFETY: the key is a constant of Foundation, and its value is a number or missing.
    let asked = unsafe {
        url.getResourceValue_forKey_error(
            &mut value,
            NSURLVolumeAvailableCapacityForImportantUsageKey,
        )
    };
    let free = value
        .filter(|_| asked.is_ok())
        .and_then(|value| value.downcast::<NSNumber>().ok())
        .map_or(0, |number| number.as_u64());
    // Some disks don't support this number, and macOS then says 0.
    if free == 0 {
        return empty_bytes(dir);
    }
    Ok(free)
}

#[cfg(not(target_os = "macos"))]
fn free_bytes(dir: &Path) -> io::Result<u64> {
    empty_bytes(dir)
}

#[cfg(unix)]
pub(super) fn empty_bytes(dir: &Path) -> io::Result<u64> {
    let disk = rustix::fs::statvfs(dir)?;
    Ok(disk.f_bavail * disk.f_frsize)
}

#[cfg(not(unix))]
pub(super) fn empty_bytes(_dir: &Path) -> io::Result<u64> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}
