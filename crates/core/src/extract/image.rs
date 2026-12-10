//! Preparing images for the vision role (spec §7.2): HEIC is converted to JPEG with macOS's
//! built-in `sips`, behind the `ImageConverter` trait so other platforms can plug in later.
//!
//! The converter only ever sees our own copy in the cache folder, named by the file's hash.
//! The user's file is never passed to `sips` and never written to.

use std::path::Path;
#[cfg(target_os = "macos")]
use std::process::Command;

/// Why an image could not be converted. No variant holds a path or `sips` output: a path
/// names the user's files, and these errors can end up in logs.
#[derive(Debug, thiserror::Error)]
pub enum ConvertError {
    #[error("converting images is not supported on this platform")]
    NotSupported,
    #[error("could not run the image converter: {0}")]
    Spawn(std::io::Error),
    /// `sips` exited with an error. Only the exit code is kept.
    #[error("the image converter failed (exit code {code:?})")]
    Failed { code: Option<i32> },
    /// `sips` can exit 0 and still write something unusable (spike #39 saw a blank page
    /// with exit code 0), so the output is checked before it is sent and paid for.
    #[error("the image converter did not write a JPEG")]
    NotJpeg,
}

/// Turns an image the model cannot read (HEIC) into a JPEG.
pub trait ImageConverter {
    /// Reads `input` and writes a JPEG to `output`. Both paths are in the cache folder.
    fn heic_to_jpeg(&self, input: &Path, output: &Path) -> Result<(), ConvertError>;
}

/// The macOS converter: `sips -s format jpeg <input> --out <output>`.
/// On other platforms it returns `ConvertError::NotSupported`, so core still builds and
/// the file is reported as not readable instead of crashing.
pub struct SipsConverter;

impl ImageConverter for SipsConverter {
    #[cfg(target_os = "macos")]
    fn heic_to_jpeg(&self, input: &Path, output: &Path) -> Result<(), ConvertError> {
        // Output is dropped, not shown: sips prints both paths, and we keep paths out of
        // errors and logs.
        let result = Command::new("/usr/bin/sips")
            .args(["-s", "format", "jpeg"])
            .arg(input)
            .arg("--out")
            .arg(output)
            .output()
            .map_err(ConvertError::Spawn)?;
        if !result.status.success() {
            return Err(ConvertError::Failed {
                code: result.status.code(),
            });
        }
        check_jpeg(output)
    }

    #[cfg(not(target_os = "macos"))]
    fn heic_to_jpeg(&self, _input: &Path, _output: &Path) -> Result<(), ConvertError> {
        Err(ConvertError::NotSupported)
    }
}

/// Every JPEG starts with these bytes (SOI marker, then the next marker's FF).
const JPEG_MAGIC: [u8; 3] = [0xFF, 0xD8, 0xFF];

/// Checks that the file at `path` exists and starts like a JPEG.
pub fn check_jpeg(path: &Path) -> Result<(), ConvertError> {
    match std::fs::read(path) {
        Ok(bytes) if bytes.starts_with(&JPEG_MAGIC) => Ok(()),
        _ => Err(ConvertError::NotJpeg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn check_jpeg_accepts_jpeg_bytes_and_refuses_others() {
        let dir = TempDir::new().unwrap();
        let jpeg = dir.path().join("a.jpg");
        std::fs::write(&jpeg, [0xFF, 0xD8, 0xFF, 0xE0, 0, 0]).unwrap();
        assert!(check_jpeg(&jpeg).is_ok());

        let png = dir.path().join("b.jpg");
        std::fs::write(&png, b"\x89PNG\r\n").unwrap();
        assert!(matches!(check_jpeg(&png), Err(ConvertError::NotJpeg)));

        let missing = dir.path().join("missing.jpg");
        assert!(matches!(check_jpeg(&missing), Err(ConvertError::NotJpeg)));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn sips_turns_the_corpus_heic_into_a_jpeg() {
        let source = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/corpus/v1/jordan/IMG_0412.HEIC");
        let dir = TempDir::new().unwrap();
        let input = dir.path().join("copy.heic");
        std::fs::copy(&source, &input).unwrap();
        let output = dir.path().join("out.jpg");

        SipsConverter.heic_to_jpeg(&input, &output).unwrap();

        assert!(check_jpeg(&output).is_ok());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn sips_fails_cleanly_on_a_file_that_is_not_an_image() {
        let dir = TempDir::new().unwrap();
        let input = dir.path().join("bad.heic");
        std::fs::write(&input, b"not an image").unwrap();
        let output = dir.path().join("out.jpg");

        let err = SipsConverter.heic_to_jpeg(&input, &output).unwrap_err();

        assert!(matches!(
            err,
            ConvertError::Failed { .. } | ConvertError::NotJpeg
        ));
        // The error never names the paths it was given.
        assert!(!err.to_string().contains("bad.heic"));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn sips_is_not_supported_off_macos() {
        let dir = TempDir::new().unwrap();
        let result = SipsConverter.heic_to_jpeg(&dir.path().join("a"), &dir.path().join("b"));
        assert!(matches!(result, Err(ConvertError::NotSupported)));
    }
}
